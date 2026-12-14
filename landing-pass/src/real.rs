//! Production implementations of the ports: bd, git, the lib.sh seam, the harness
//! programs, /proc and the clock.

use crate::model::{BeadRow, IncidentFiling, LandMode, Rebase, Recut, RepoRow, Settings};
use crate::ports::{Beads, Clock, Git, ImageCheck, Lib, Procs, Tools};
use crate::report::Reporter;
use crate::seam::{self, Op, FIELD};
use crate::util::{command, run_capture, unix_now};
use spira_config::bounded::Counted as _;
use spira_store::lifecycle_row::Delivery;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

// ──────────────────────────────────────────────────────────────────────────────
// The lib.sh seam
// ──────────────────────────────────────────────────────────────────────────────

pub struct SeamRunner<'a> {
    pub home: PathBuf,
    pub out: &'a Reporter,
}

impl<'a> SeamRunner<'a> {
    /// Run one seam op; lib.sh log lines are passed through to the pass's stdout and
    /// `progress` lines become movements. Returns (status, answer).
    pub fn call(&self, op: Op, values: &[&str]) -> (i32, String) {
        let home = self.home.to_string_lossy().into_owned();
        let mut all: Vec<&str> = vec![&home];
        all.extend_from_slice(values);
        let bytes = seam::stdin_bytes(op, &all);
        // FORK-EDGE: needs Rust ports of what the remaining seam ops run — the conf.sh context
        // (SPIRA_REPO_DERIVED, spira_toml_file, the unregistered keys), rebase_branch/recut_onto
        // (a rebase-stale library), spira_git_push (a queue-helpers library), bead_reopen/
        // bump_requeue/requeues_of (spira-claim's library), spira_event (bead's library).
        let mut c = command("bash");
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        match spira_config::release_env::child_path_env_for_process() {
            Ok(e) => c.envs(e),
            Err(e) => {
                self.out
                    .log(&format!("landing: the lib.sh seam could not start ({e})"));
                return (-1, String::new());
            }
        };
        let mut child = match c.counted().spawn() {
            Ok(ch) => ch,
            Err(e) => {
                self.out
                    .log(&format!("landing: the lib.sh seam could not start ({e})"));
                return (-1, String::new());
            }
        };
        crate::util::CURRENT_CHILD.store(child.id() as i32, std::sync::atomic::Ordering::SeqCst);
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(&bytes);
        }
        let o = child.wait_with_output();
        crate::util::CURRENT_CHILD.store(0, std::sync::atomic::Ordering::SeqCst);
        let Ok(o) = o else { return (-1, String::new()) };
        let printed = seam::split(&String::from_utf8_lossy(&o.stdout));
        for l in &printed.logs {
            self.out.raw(l);
        }
        for p in &printed.progress {
            self.out.progress(p);
        }
        (o.status.code().unwrap_or(-1), printed.answer)
    }
}

/// Resolve settings and every repository through lib.sh (seam S1): the one resolver.
pub fn load_context(home: &Path, out: &Reporter) -> Result<(Settings, Vec<RepoRow>), String> {
    let sr = SeamRunner {
        home: home.to_path_buf(),
        out,
    };
    let (rc, answer) = sr.call(Op::Context, &[]);
    if rc != 0 {
        return Err(format!(
            "the context seam exited {rc} (is {}/lib.sh loadable?)",
            home.display()
        ));
    }
    parse_context(&answer, home)
}

/// The repo registry, in-process (sp-o88bx, "wave 4.12": family W — `spira_landref`/
/// `ref_remote`/`ref_branch`/`qualify_base_ref`/`spira_publish_forge` — the CONTEXT seam's
/// per-repo loop used to shell into, once per function per repository). `Registry::from_env`
/// (sp-k6lku, following the structural fix for sp-z3eyk) is the one production door onto
/// a registry: building one from a bare `std::env::vars()` directly, with no resolution,
/// found NO map and NO landref in production (conf.sh exports none of `SPIRA_REPO_MAP`/
/// `SPIRA_HOME_REPO`/`SPIRA_REPO`/`SPIRA_REPO_DERIVED`); `from_env` resolves them
/// in-process instead.
fn repo_registry(home: &Path) -> spira_config::repos::Registry {
    spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), home)
}

/// The base-ref columns (family W) for one already-resolved `(name, path, mode)` — ported
/// verbatim from the CONTEXT seam's own per-repo loop (sp-o88bx, "wave 4.12"): nothing when
/// `path` is empty or not a real checkout; `forge_ref` is the qualified publish target under
/// `queue.local`, else the same as `base_fq`.
fn resolve_base_refs(
    reg: &spira_config::repos::Registry,
    name: &str,
    path: &Path,
    mode: &LandMode,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
) {
    if path.as_os_str().is_empty() || !path.join(".git").exists() {
        return (None, None, None, String::new(), None);
    }
    let path_s = path.to_string_lossy().into_owned();
    let Some(landref) = spira_config::repos::landref(reg, &path_s) else {
        return (None, None, None, String::new(), None);
    };
    let base_remote = spira_config::repos::ref_remote(&landref, Some(&path_s));
    let base_branch = spira_config::repos::ref_branch(&landref);
    let base_fq = spira_config::repos::qualify_base_ref(&landref, &path_s);
    let forge_ref = if *mode == LandMode::QueueLocal {
        spira_config::repos::publish_forge(reg, name, &std::env::vars().collect())
            .map(|(remote, branch)| format!("refs/remotes/{remote}/{branch}"))
    } else {
        Some(base_fq.clone())
    };
    (
        Some(landref),
        Some(base_fq),
        base_remote,
        base_branch,
        forge_ref,
    )
}

pub fn parse_context(answer: &str, home: &Path) -> Result<(Settings, Vec<RepoRow>), String> {
    let mut kv: BTreeMap<String, String> = BTreeMap::new();
    for rec in answer.split('\0') {
        let Some((k, v)) = rec.split_once('=') else {
            continue;
        };
        kv.insert(k.into(), v.into());
    }
    let run = kv.get("run").cloned().unwrap_or_default();
    if run.is_empty() {
        return Err("the context seam named no SPIRA_RUN".into());
    }
    // spira_home_repo/spira_repos/repo_root/repo_land (family U) in-process (sp-k6lku,
    // "wave 4.13"): the seam above no longer emits "repo=" records or "home_repo" at all.
    let reg = repo_registry(home);
    let repos: Vec<RepoRow> = reg
        .all()
        .into_iter()
        .map(|name| {
            let path = reg.root(&name).map(PathBuf::from).unwrap_or_default();
            let mode = LandMode::parse(&reg.land(&name));
            let (landref, base_fq, base_remote, base_branch, forge_ref) =
                resolve_base_refs(&reg, &name, &path, &mode);
            RepoRow {
                name,
                path,
                mode,
                landref,
                base_fq,
                base_remote,
                base_branch,
                forge_ref,
            }
        })
        .collect();
    let g = |k: &str| kv.get(k).cloned().unwrap_or_default();
    let num = |k: &str, d: i64| {
        kv.get(k)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(d)
    };
    let path_opt = |k: &str| kv.get(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let s = Settings {
        home: path_opt("home").unwrap_or_else(|| home.to_path_buf()),
        run: PathBuf::from(&run),
        repo: PathBuf::from(g("repo")),
        bd_timeout: num("bd_timeout", 180).max(1) as u64,
        home_repo: reg.home_repo().to_string(),
        land_maxsec: num("land_maxsec", 3600),
        gate_reserve: num("gate_reserve", 1200),
        gate_timeout: num("gate_timeout", 2700),
        gate_lock_wait: kv.get("gate_lock_wait").filter(|v| !v.is_empty()).cloned(),
        certify_par: certify_par(kv.get("certify_par").map(String::as_str)),
        gate_worker: num("gate_worker", 1) != 0,
        verdict_ttl: num("verdict_ttl", 0).max(0) as u64,
        verdicts: path_opt("verdicts").unwrap_or_else(|| PathBuf::from(&run).join("verdicts")),
        deferral_escalate_at: num("deferral_at", 5).max(0) as u32,
        cutover_label: g("cutover_label"),
        submitted_label: g("submitted_label"),
        rebase_escalate_at: num("rebase_escalate_at", 3).max(0) as u32,
        git_name: g("git_name"),
        git_email: g("git_email"),
        // Every harness tool from the declared release.
        queue_bin: Some(PathBuf::from(spira_config::release_env::tool("queue")?)),
        queue_dir: path_opt("queue_dir").unwrap_or_else(|| PathBuf::from(&run).join("queue")),
        lc_bin: Some(PathBuf::from(spira_store::lifecycle_row::lc_bin()?)),
        halt_grace: num("halt_grace", 30).max(0) as u64,
        path: kv.get("path").filter(|v| !v.is_empty()).cloned(),
        bdjson_fixture: path_opt("bdjson_fixture"),
        pr_refresh_max: num("pr_refresh_max", 5).max(0) as u32,
        batcher_enable: kv
            .get("batcher_enable")
            .map(|v| v.trim() != "0")
            .unwrap_or(true),
        batcher_forge_enable: kv
            .get("batcher_forge_enable")
            .map(|v| v.trim() != "0")
            .unwrap_or(true),
        toml: path_opt("toml"),
        // Empty only when conf.sh itself did not run (a stand-in lib.sh in a unit test);
        // in production conf.sh always sets SPIRA_ASK_LABEL before this seam reads it, so
        // no fallback literal belongs here (law-schema-over-code).
        noverdict_max: num("noverdict_max", 3).max(1) as u32,
        noverdict_class_window: num("noverdict_class_window", 86_400).max(0),
        gate_backoff: num("gate_backoff", 300).max(0),
        mender_deadline: num("mender_deadline", 300).max(1),
        mender_label: g("mender_label"),
        scope_label: g("scope_label"),
        unrounded_grace: num("unrounded_grace", 3600).max(0),
        rebase_decompose_files: num("rebase_decompose_files", 4).max(1) as u32,
        rebase_generated_files: g("rebase_generated_files"),
        repo_map_ok: g("repo_map_ok") == "1",
        text_only: crate::text_only::parse_allow(&spira_config::process::cfg(
            "SPIRA_QUEUE_TEXT_ONLY",
        )?),
        test_review_armed: spira_config::process::cfg(gate::test_review::ARMED_KEY)?.trim() == "1",
        gate_judge_deadline_secs: {
            let v = spira_config::process::cfg("SPIRA_GATE_JUDGE_DEADLINE_SECS")?;
            v.trim().parse().map_err(|_| {
                format!("SPIRA_GATE_JUDGE_DEADLINE_SECS is not a number of seconds: {v:?}")
            })?
        },
    };
    Ok((s, repos))
}

/// `SPIRA_CERTIFY_PAR` as the landing pass reads it: a positive integer, else 4 (D14 (b)).
pub fn certify_par(v: Option<&str>) -> usize {
    match v.map(str::trim).and_then(|v| v.parse::<usize>().ok()) {
        Some(n) if n > 0 => n,
        _ => 4,
    }
}

/// Sets `test_review_armed` off in `file` with the `spira-config` at `program`, as a program's write.
pub fn disarm_reviewer_in(program: &str, file: &str) -> Result<(), String> {
    let out = spira_config::bounded::bounded_for(program, "30")
        .args([
            "set",
            "--by",
            "program",
            "spira.test_review_armed",
            "false",
            file,
        ])
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    out.status.success().then_some(()).ok_or_else(|| {
        format!(
            "spira-config set exited {}: {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        )
    })
}

pub struct RealLib<'a> {
    pub seam: SeamRunner<'a>,
    /// sp-31hjr (family C, asks/escalation): the settings and bead reads the native
    /// `ask_*`/`noverdict` methods need, that the seam used to resolve inside lib.sh.
    pub s: Settings,
    pub beads: RealBeads,
    /// Where a no-verdict is said.
    pub bus: spira_pub::report::Bus,
}

fn p(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

impl<'a> RealLib<'a> {
    /// The streak just counted, on the [`spira_pub::topics::NOVERDICTS`] topic of `key`: what
    /// its counter is filed under, the bead or, host-wide, the reason.
    fn say_noverdict(
        &self,
        key: &str,
        branch: &str,
        repo: &str,
        reason: &str,
        outcome: &str,
        count: u64,
    ) {
        let to = spira_pub::report::Reporter {
            bus: self.bus.clone(),
            name: "landing-pass".into(),
        };
        let value = serde_json::json!({"branch": branch, "reason": reason, "outcome": outcome, "count": count, "at": unix_now()});
        to.say(&spira_pub::topics::noverdict(repo, key), Some(&value));
    }

    /// The store, in-process: the beads reader's client.
    fn lc(&self) -> Result<spira_store::lc_call::LcClient, String> {
        self.beads.lc()
    }

    /// A delivery exit on the store, as the events it is. A refused delivery event, or an exit
    /// that records nothing, is a loud line, never a swallowed status.
    fn deliver_checked(&self, d: &Delivery, id: &str) -> bool {
        use spira_store::lifecycle_row::{deliver_on, Delivered};
        let verb = d.name();
        let done = match self.lc() {
            Ok(c) => deliver_on(&c, id, d, d.actor()).map_err(|e| e.trim().to_string()),
            Err(e) => {
                self.seam
                    .out
                    .log(&format!("landing-pass: {id}: the lifecycle store: {e}"));
                Err("the store could not be reached".to_string())
            }
        };
        let why = match done {
            Ok(Delivered::Recorded) => return true,
            Ok(Delivered::NotRecorded(why)) => why.to_string(),
            Err(e) => e,
        };
        let line = format!(
            "landing-pass: {id}: LIFECYCLE: spira-lc deliver {verb} did not happen ({why})"
        );
        self.seam.out.log(&line);
        eprintln!("{line}");
        false
    }
    fn content_on_base_checked(&self, id: &str, proof: &str) -> bool {
        use spira_store::lifecycle_row::{content_on_base_on, LandedRecord};
        match self
            .lc()
            .and_then(|c| content_on_base_on(&c, id, proof, "landing-pass"))
        {
            Ok(LandedRecord::Recorded) => true,
            Ok(LandedRecord::Nothing { state }) => {
                let why = if spira_store::lc_state::is_terminal(&state) {
                    format!("already {state}")
                } else {
                    format!("{state} and holding an ask")
                };
                self.seam.out.log(&format!(
                    "landing-pass: {id}: {why} — no ContentOnBase sent"
                ));
                false
            }
            Err(e) => {
                self.seam.out.log(&format!(
                    "landing-pass: {id}: LIFECYCLE: spira-lc content-on-base did not happen: {}",
                    e.trim()
                ));
                false
            }
        }
    }

    /// A standing condition is mailed once: the escalation is already in the Concierge's
    /// mailbox, read or not, under its subject.
    fn ask_already_open(&self, subject: &str) -> bool {
        mailed_to_escalation_box(subject)
    }

    /// `mail send <to> --from <from> --subject <subject> --kind <kind> [--default <d>]`,
    /// `body` on stdin. Every escalation path below goes through this one subprocess call
    /// (sp-gypjk: by bare name), so an escalation that silently drops a message would show
    /// up here, not three times over.
    #[allow(clippy::too_many_arguments)]
    fn send_mail(
        &self,
        to: &str,
        from: &str,
        subject: &str,
        kind: &str,
        default: Option<&str>,
        bead: &str,
        body: &str,
    ) -> bool {
        match mail_send(to, from, subject, kind, default, bead, body) {
            Ok(()) => true,
            Err(why) => {
                self.seam
                    .out
                    .progress(&format!("mail send {to} refused: {why}"));
                false
            }
        }
    }

    /// lib.sh `spira_ask_machinery` — a per-branch machinery-fault ask, deduped on
    /// "<branch> cannot be judged".
    #[allow(clippy::too_many_arguments)]
    fn ask_machinery(
        &self,
        id: &str,
        branch: &str,
        repo: &str,
        outcome: &str,
        reason: &str,
        n: u32,
        out: &str,
    ) -> Result<(), String> {
        if self.ask_already_open(&crate::ask::machinery_subject(branch)) {
            return Ok(());
        }
        let ev = crate::util::tail_lines(out, 20);
        let (subj, dflt, body) =
            crate::ask::machinery_mail(id, branch, repo, outcome, reason, n, &ev);
        mail_send(
            crate::ask::ESCALATE_TO,
            "Landing gate <gate@spira>",
            &subj,
            "question",
            Some(&dflt),
            id,
            &body,
        )
    }

    /// lib.sh `spira_ask_machinery_class` — one ask per (repo, reason) class, naming every
    /// branch it touched, deduped on "<repo> cannot be judged: <outcome> (<reason>)".
    fn ask_machinery_class(
        &self,
        repo: &str,
        reason: &str,
        branches: &str,
        outcome: &str,
        n: u32,
        out: &str,
    ) -> Result<(), String> {
        if self.ask_already_open(&crate::ask::machinery_class_subject(repo, outcome, reason)) {
            return Ok(());
        }
        let ev = crate::util::tail_lines(out, 20);
        let lead_bead = branches
            .split(',')
            .next()
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("");
        let (subj, dflt, body) =
            crate::ask::machinery_class_mail(repo, reason, branches, outcome, n, &ev);
        if self.ask_already_open(&subj) {
            return Ok(());
        }
        mail_send(
            crate::ask::ESCALATE_TO,
            "Landing gate <gate@spira>",
            &subj,
            "question",
            Some(&dflt),
            lead_bead,
            &body,
        )
    }
}

fn mailed_to_escalation_box(subject: &str) -> bool {
    if subject.is_empty() {
        return false;
    }
    let Ok(env) = mail::env::Env::load() else {
        return false;
    };
    let dir = mail::maildir::mail_dir(&env, crate::ask::ESCALATE_TO);
    ["new", "cur"]
        .iter()
        .flat_map(|d| mail::maildir::sorted_entries(&dir.join(d)))
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .any(|m| mail::message::header_ci_before_blank(&m, "subject").contains(subject))
}

/// `mail send <to> --from … --subject … --kind … [--default …] [--bead …]`, in-process through
/// the mail library: the same validation, body and recorded send the `mail` CLI runs.
#[allow(clippy::too_many_arguments)]
fn mail_send(
    to: &str,
    from: &str,
    subject: &str,
    kind: &str,
    default: Option<&str>,
    bead: &str,
    body: &str,
) -> Result<(), String> {
    mail_send_classed(to, from, (subject, kind), default, bead, body, "")
}

#[allow(clippy::too_many_arguments)]
fn mail_send_classed(
    to: &str,
    from: &str,
    (subject, kind): (&str, &str),
    default: Option<&str>,
    bead: &str,
    body: &str,
    class: &str,
) -> Result<(), String> {
    let env = mail::env::Env::load()?;
    mail::maildir::mailbox_valid(to).map_err(|e| format!("send: {e}"))?;
    let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
    let args = mail::cmds::SendArgs {
        mailbox: to,
        from: Some(from),
        subject,
        kind,
        default: default.unwrap_or(""),
        class,
        bead,
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    mail::cmds::send_recorded(&bd, &env, &args, body.to_string())
        .map(|_| ())
        .map_err(|e| format!("send: {e}"))
}

fn class_window_closed(anchor: &Path, window: i64, now: u64) -> bool {
    let Ok(md) = std::fs::metadata(anchor) else {
        return false;
    };
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    now.saturating_sub(mtime) as i64 >= window
}

impl<'a> Lib for RealLib<'a> {
    fn gate_owned(&self, repo: &str) -> Result<Vec<String>, String> {
        spira_config::gate_owned::read(repo)
    }
    fn reopen(&self, id: &str, cause: &str, note: &str) {
        self.seam.call(Op::Reopen, &[id, cause, note]);
    }
    fn event(&self, kind: &str, id: &str, title: &str, detail: &str) {
        self.seam.call(Op::Event, &[kind, id, title, detail]);
    }
    /// lib.sh `spira_land_noverdict` — ported natively (sp-31hjr; was the S5 seam). A
    /// host-wide reason (see `is_host_wide_reason`) is counted and escalated BY CLASS (repo+reason), since a dead
    /// container makes every branch fail identically; any other reason is per-branch. The
    /// class window resets after `noverdict_class_window` so a fault that went away and
    /// came back later escalates again rather than being silenced forever.
    fn noverdict(
        &self,
        id: &str,
        branch: &str,
        repo: &str,
        reason: &str,
        outcome: &str,
        out: &str,
    ) {
        self.bump_requeue(id, &format!("gate-no-verdict:{reason}"));
        let dir = self.s.run.join("noverdict");
        let _ = std::fs::create_dir_all(&dir);
        let max = self.s.noverdict_max as u64;

        if crate::ask::is_host_wide_reason(reason) {
            let key = crate::util::branch_key(&format!("{repo}-{reason}"));
            let file = dir.join(&key);
            let asked = dir.join(format!("{key}.asked"));
            let branches_file = dir.join(format!("{key}.branches"));
            let since = dir.join(format!("{key}.since"));
            let refused = dir.join(format!("{key}.refused"));
            let anchor = if asked.exists() { &asked } else { &since };
            if class_window_closed(anchor, self.s.noverdict_class_window, unix_now()) {
                for f in [&file, &asked, &branches_file, &since, &refused] {
                    let _ = std::fs::remove_file(f);
                }
            }
            if !since.exists() {
                let _ = std::fs::write(&since, "");
            }
            let n = std::fs::read_to_string(&file)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0)
                + 1;
            let _ = crate::util::atomic_write(&file, &n.to_string());
            self.say_noverdict(reason, branch, repo, reason, outcome, n);
            let existing = std::fs::read_to_string(&branches_file).unwrap_or_default();
            if !existing.lines().any(|l| l == branch) {
                let mut f = existing;
                f.push_str(branch);
                f.push('\n');
                let _ = crate::util::atomic_write(&branches_file, &f);
            }
            if n >= max && !asked.exists() {
                let branches_csv = std::fs::read_to_string(&branches_file)
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(",");
                let branches = if branches_csv.is_empty() {
                    branch
                } else {
                    &branches_csv
                };
                match self.ask_machinery_class(repo, reason, branches, outcome, n as u32, out) {
                    Ok(()) => {
                        let _ = std::fs::write(&asked, "");
                        let _ = std::fs::remove_file(&refused);
                        self.seam.out.progress(&format!("escalated {repo} — {outcome} x{n} in a day ({reason}) across {branches}"));
                    }
                    Err(why) if !refused.exists() => {
                        let _ = std::fs::write(&refused, "");
                        self.seam.out.progress(&format!("escalation refused, will retry — {repo} {outcome} x{n} in a day ({reason}) across {branches}: {why}"));
                    }
                    Err(_) => {}
                }
            }
            return;
        }

        let key = crate::util::branch_key(&format!("{branch}-{reason}"));
        let file = dir.join(&key);
        let asked = dir.join(format!("{key}.asked"));
        let n = std::fs::read_to_string(&file)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0)
            + 1;
        let _ = crate::util::atomic_write(&file, &n.to_string());
        self.say_noverdict(id, branch, repo, reason, outcome, n);
        if n >= max && !asked.exists() {
            match self.ask_machinery(id, branch, repo, outcome, reason, n as u32, out) {
                Ok(()) => {
                    let _ = std::fs::write(&asked, "");
                    self.seam
                        .out
                        .progress(&format!("escalated {id} — {outcome} x{n} on {branch}"));
                }
                Err(why) => self.seam.out.progress(&format!(
                    "escalation refused, will retry — {id} {outcome} x{n} on {branch}: {why}"
                )),
            }
        }
    }
    fn file_incident(&self, f: &IncidentFiling) -> Result<String, String> {
        incident::intake::file_payload_with_id(&f.title, f.body.as_bytes(), |e| {
            incident_tune(f, e)
        })?
        .named()
        .ok_or_else(|| "the intake filed nothing".into())
    }
    fn ask_retire_reviewer(
        &self,
        bead: &str,
        subject: &str,
        default: &str,
        body: &str,
    ) -> Result<(), String> {
        mail_send_classed(
            "operator",
            "Landing gate <gate@spira>",
            (subject, "question"),
            Some(default),
            bead,
            body,
            "design",
        )
    }
    fn disarm_reviewer(&self) -> Result<(), String> {
        let spec = spira_config::process::spec()?;
        let file = spec.rsplit(':').next().unwrap_or_default();
        disarm_reviewer_in(&spira_config::release_env::tool("spira-config")?, file)
    }
    fn file_reviewer_removal(&self, subject: &str) -> Result<String, String> {
        let (title, body) = crate::refute::removal_item(subject);
        let repo = self.s.home_repo.clone();
        let labels = if self.s.scope_label.is_empty() {
            format!("repo:{repo}")
        } else {
            format!("{},repo:{repo}", self.s.scope_label)
        };
        let reference = format!("test-review-retire:{subject}");
        let settled = incident::intake::file_payload_with_id(&title, body.as_bytes(), |e| {
            e.reference = Some(reference.clone());
            e.cause = "test-review-retire".into();
            e.repo = Some(repo.clone());
            e.actor = Some("landing".into());
            e.kind = "task".into();
            e.priority = "2".into();
            e.labels = labels.clone();
            e.clear = incident::clear::no_clear();
        })?;
        settled
            .named()
            .ok_or_else(|| "the intake filed nothing".into())
    }
    fn close_incident(&self, reference: &str, evidence: &str) -> Result<(), String> {
        let env = incident::intake::Env::load()?;
        let reporter = spira_pub::report::Reporter::new("incident");
        incident::alarm::clear_held(&env, &reporter, reference)?;
        self.seam
            .out
            .log(&format!("cleared {reference}: {evidence}"));
        Ok(())
    }
    fn start_death_diagnosis(
        &self,
        case: &spira_config::gate_death::Case,
        case_path: &Path,
    ) -> Result<String, String> {
        let (title, body) = death_call(case, case_path);
        let labels = death_labels(&self.s, &case.repo);
        let reference = format!("gate-death:{}:{}", case.repo, case.tip);
        let settled = incident::intake::file_payload_with_id(&title, body.as_bytes(), |e| {
            e.reference = Some(reference.clone());
            e.cause = "gate-death".into();
            e.repo = Some(case.repo.clone());
            e.actor = Some("landing".into());
            e.kind = "bug".into();
            e.priority = "1".into();
            e.labels = labels.clone();
            e.clear = incident::clear::no_clear();
        })?;
        settled
            .named()
            .ok_or_else(|| "the intake filed nothing".into())
    }
    /// lib.sh `spira_ask_rebase_loop` — ported natively (sp-31hjr; was the S7 seam). Mail
    /// send **concierge**, kind note — every call, never deduped: the repetition is
    /// reported every time the caller's own escalate-at threshold fires.
    fn ask_rebase_loop(&self, args: &[&str]) {
        let get = |i: usize| args.get(i).copied().unwrap_or("");
        let (id, branch, repo, n, conflicts, others) =
            (get(0), get(1), get(2), get(3), get(4), get(5));
        let repo_dir = args.get(6).copied().filter(|s| !s.is_empty());
        let base = args.get(7).copied().filter(|s| !s.is_empty());

        let row = self
            .beads
            .show(&[id.to_string()])
            .ok()
            .and_then(|r| r.into_iter().next());
        let bead_title = row
            .as_ref()
            .map(|r| r.title.as_str())
            .filter(|t| !t.is_empty());
        let bead_status = row
            .as_ref()
            .map(|r| r.state.as_str())
            .filter(|s| !s.is_empty());

        let (mut tip_short, mut ahead, mut nfiles) = (String::new(), String::new(), 0u32);
        if let (Some(rd), Some(base)) = (repo_dir, base) {
            let rd = Path::new(rd);
            let mut c = git(rd);
            c.args(["rev-parse", "--short", branch]);
            tip_short = git_out(c).unwrap_or_default();
            let mut c = git(rd);
            c.args(["rev-list", "--count", &format!("{base}..{branch}")]);
            ahead = git_out(c).unwrap_or_else(|| "?".into());
            let mut c = git(rd);
            c.args(["diff", "--name-only", &format!("{base}...{branch}")]);
            nfiles = git_out(c)
                .unwrap_or_default()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count() as u32;
        }
        let rctx = crate::ask::RebaseLoopCtx {
            bead_title,
            bead_status,
            tip_short: Some(tip_short.as_str()).filter(|s| !s.is_empty()),
            ahead: Some(ahead.as_str()).filter(|s| !s.is_empty()),
            nfiles,
        };
        let (subj, body) = crate::ask::rebase_loop_mail(
            id,
            branch,
            repo,
            n,
            conflicts,
            others,
            base,
            &rctx,
            self.s.rebase_decompose_files,
            &self.s.rebase_generated_files,
        );
        let (to, kind) = crate::ask::REBASE_LOOP_TO;
        self.send_mail(
            to,
            "Landing gate <gate@spira>",
            &subj,
            kind,
            None,
            id,
            &body,
        );
    }
    /// lib.sh `spira_ask_red_recurring` — ported natively (sp-31hjr; was the S7 seam).
    fn ask_red_recurring(&self, id: &str, branch: &str, repo: &str, class: &str, first_at: &str) {
        if self.ask_already_open(&crate::ask::red_recurring_subject(branch, class)) {
            return;
        }
        let first_epoch: i64 = first_at.trim().parse().unwrap_or(0);
        let elapsed_h = if first_epoch > 0 {
            (unix_now() as i64 - first_epoch) / 3600
        } else {
            0
        };
        let (subj, dflt, body) = crate::ask::red_recurring_mail(id, branch, repo, class, elapsed_h);
        if self.ask_already_open(&subj) {
            return;
        }
        self.send_mail(
            crate::ask::ESCALATE_TO,
            "Landing gate <gate@spira>",
            &subj,
            "question",
            Some(&dflt),
            id,
            &body,
        );
    }
    /// lib.sh `spira_ask_rebase_refused` — ported natively (sp-31hjr; was the S7 seam).
    fn ask_rebase_refused(&self, id: &str, branch: &str, repo: &str, reason: &str) {
        if self.ask_already_open(&crate::ask::rebase_refused_subject(branch)) {
            return;
        }
        let (subj, dflt, body) = crate::ask::rebase_refused_mail(id, branch, repo, reason);
        self.send_mail(
            crate::ask::ESCALATE_TO,
            "Landing gate <gate@spira>",
            &subj,
            "question",
            Some(&dflt),
            id,
            &body,
        );
    }
    /// lib.sh `spira_ask_budget_deferred` — ported natively (sp-31hjr; was the S7 seam).
    /// Kind `alert`, no `--default` (unlike every other ask in this family).
    fn ask_budget_deferred(&self, branch: &str, repo: &str, n: u32) {
        if self.ask_already_open(&crate::ask::budget_deferred_subject(branch)) {
            return;
        }
        let (subj, body) = crate::ask::budget_deferred_mail(branch, repo, n);
        self.send_mail(
            crate::ask::ESCALATE_TO,
            "Landing gate <gate@spira>",
            &subj,
            "alert",
            None,
            branch.rsplit('/').next().unwrap_or(""),
            &body,
        );
    }
    fn ask_repo_unreadable(&self, repo: &str, path: &Path) {
        let subj = crate::ask::repo_unreadable_subject(repo);
        if self.ask_already_open(&subj) {
            return;
        }
        let (subj, body) = crate::ask::repo_unreadable_mail(repo, path);
        self.send_mail(
            crate::ask::ESCALATE_TO,
            "Landing gate <gate@spira>",
            &subj,
            "alert",
            None,
            repo,
            &body,
        );
    }
    fn rebase(&self, branch: &str, onto: &str, repo: &Path, name: &str) -> Rebase {
        let (rc, ans) = self.seam.call(Op::Rebase, &[branch, onto, &p(repo), name]);
        let f: Vec<&str> = ans.split(FIELD).collect();
        let get = |i: usize| f.get(i).map(|s| s.to_string()).unwrap_or_default();
        let mut failure = get(0);
        if rc != 0 && failure.is_empty() {
            failure = if rc == 96 {
                "no-lib".into()
            } else {
                "unknown".into()
            };
        }
        Rebase {
            ok: rc == 0,
            failure: if rc == 0 { String::new() } else { failure },
            conflicts: get(1),
            refused_reason: get(2),
        }
    }
    fn recut(&self, branch: &str, onto: &str, repo: &Path, name: &str) -> Recut {
        let (rc, ans) = self.seam.call(Op::Recut, &[branch, onto, &p(repo), name]);
        let (a, c) = ans.split_once(FIELD).unwrap_or((ans.as_str(), ""));
        Recut {
            ok: rc == 0,
            applied: a.trim().parse().unwrap_or(0),
            conflicts: c.to_string(),
        }
    }
    fn bump_requeue(&self, id: &str, reason: &str) {
        self.seam.call(Op::BumpRequeue, &[id, reason]);
    }
    fn requeues_of(&self, id: &str) -> u32 {
        self.seam
            .call(Op::RequeuesOf, &[id])
            .1
            .trim()
            .parse()
            .unwrap_or(0)
    }
    /// lib.sh `conflict_reopen_note` — ported natively (sp-81t4d, "wave 4.17": family R;
    /// was the S10 seam). `args`: `<repo> <br> <base> <name> <conflicts> <actor> [rq_n]`,
    /// exactly `push.rs`'s own call shape.
    fn conflict_note(&self, args: &[&str]) -> String {
        let get = |i: usize| args.get(i).copied().unwrap_or("");
        let rq_n = args
            .get(6)
            .copied()
            .filter(|s| !s.is_empty())
            .unwrap_or("1");
        crate::land_verify::conflict_reopen_note(
            &RealGit,
            Path::new(get(0)),
            get(1),
            get(2),
            get(3),
            get(4),
            get(5),
            rq_n,
        )
    }
    /// lib.sh `other_beads_on_conflicts` — ported natively (sp-81t4d, "wave 4.17": family
    /// R; was the S10 seam).
    fn other_beads(&self, repo: &Path, branch: &str, base: &str, files: &str) -> String {
        crate::land_verify::other_beads_on_conflicts(&RealGit, repo, branch, base, files)
    }
    /// lib.sh `pr_merged` — ported natively (sp-81t4d, "wave 4.17": family R; was the S11
    /// seam). Reaches the network directly (`ghq`), the same program the seam shelled into.
    fn pr_merged(&self, repo: &Path, branch: &str) -> bool {
        crate::land_verify::pr_merged(repo, branch)
    }
    /// The store's `bd-note`, in-process; best-effort, as the bdq note it replaces was.
    fn note(&self, id: &str, text: &str) {
        if let Ok(c) = self.lc() {
            let _ = crate::lifecycle::run(&c, &["bd-note", id, text, "--writer", "landing-pass"]);
        }
    }
    fn push(&self, tree: &Path, remote: &str, refspec: &str) -> Result<(), String> {
        let (rc, err) = self.seam.call(Op::Push, &[&p(tree), remote, refspec]);
        if rc == 0 {
            Ok(())
        } else {
            Err(err)
        }
    }
    /// lib.sh `land_subject` — ported natively (sp-81t4d, "wave 4.17": family R; was the
    /// S14 seam). The bead's title comes from this crate's own bd read, not a second
    /// subprocess.
    fn land_subject(&self, id: &str) -> String {
        let title = self
            .beads
            .show(&[id.to_string()])
            .ok()
            .and_then(|rows| rows.into_iter().next())
            .map(|r| crate::land_verify::collapse_title(&r.title))
            .unwrap_or_default();
        crate::land_verify::land_subject(id, &title)
    }
    fn deliver_delivered(&self, id: &str, sha: &str) {
        self.deliver_checked(
            &Delivery::PushDelivered {
                sha: sha.to_string(),
            },
            id,
        );
    }
    /// The bash close-on-land — ported natively (sp-81t4d, "wave 4.17": family R; was
    /// the S16 seam's second half — `gh_issue_closeout`, S16's other half, is unchanged).
    fn close_on_land(&self, id: &str, sha: &str) {
        let row = self
            .beads
            .show(&[id.to_string()])
            .ok()
            .and_then(|rows| rows.into_iter().next());
        crate::land_verify::close_on_land(
            &RealGit,
            self.seam.out,
            &self.s.home,
            row.as_ref(),
            id,
            sha,
        );
    }
    /// `hel prune <repo>`, in-process: hel's own worktree prune, logged to its reap log.
    fn content_on_base(&self, id: &str, proof: &str) -> bool {
        self.content_on_base_checked(id, proof)
    }
    fn reap_landed(&self, id: &str, branch: &str, repo: &Path, why: &str) -> Result<(), String> {
        crate::land_verify::hel_reap(id, branch, &repo.to_string_lossy(), why)
    }
    fn prune_worktrees(&self, repo: &Path) {
        let _ = hel::reap::prune_worktrees(&hel::real::reaplog_path_in(&self.s.run), repo);
    }
    /// lib.sh `spira_ask_refresh_loop` — ported natively (sp-31hjr; was the S19 seam).
    /// Deduped on the bead id ("<id> refresh cap"), not the branch — one alert per cap.
    fn ask_refresh_loop(
        &self,
        repo: &Path,
        name: &str,
        branch: &str,
        id: &str,
        base_fq: &str,
        n: u32,
    ) {
        if self.ask_already_open(&crate::ask::refresh_loop_subject(id)) {
            return;
        }
        let mut c = git(repo);
        c.args(["rev-list", "--count", &format!("{branch}..{base_fq}")]);
        let behind = git_out(c).unwrap_or_else(|| "?".into());
        let ctx = self.beads.context(id, unix_now() as i64);
        let (subj, dflt, body) = crate::ask::refresh_loop_mail(
            id,
            branch,
            name,
            base_fq,
            &behind,
            n,
            self.s.pr_refresh_max,
            &ctx,
        );
        if self.ask_already_open(&subj) {
            return;
        }
        self.send_mail(
            crate::ask::ESCALATE_TO,
            "Landing gate <gate@spira>",
            &subj,
            "question",
            Some(&dflt),
            id,
            &body,
        );
    }
    fn deliver_pr_merged(&self, repo: &Path, id: &str, branch: &str, merge_sha: &str) -> bool {
        self.deliver_checked(&crate::pr::merged_delivery(repo, branch, merge_sha), id)
    }
    fn force_push(&self, repo: &Path, remote: &str, branch: &str) -> Result<(), String> {
        let (rc, err) = self.seam.call(Op::ForcePush, &[&p(repo), remote, branch]);
        if rc == 0 {
            Ok(())
        } else {
            Err(err)
        }
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// The bead store (read only)
// ──────────────────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct RealBeads {
    pub home: PathBuf,
    pub timeout: u64,
    pub home_repo: String,
    pub fixture: Option<PathBuf>,
    /// The lifecycle machine every row's state is read from (sp-mve9i). None for a
    /// content-only reader (a title): every row's state is then `-`, never handed on.
    pub lc_bin: Option<PathBuf>,
    /// A pinned store client (tests); `None` resolves one from `lc_bin`.
    pub client: Option<spira_store::lc_call::LcClient>,
}

/// `json_only`: bd can print warnings on stdout before the payload.
pub fn json_only(s: &str) -> &str {
    let mut off = 0;
    for line in s.split_inclusive('\n') {
        if line.starts_with('[') || line.starts_with('{') {
            return &s[off..];
        }
        off += line.len();
    }
    ""
}

impl RealBeads {
    /// The store, in-process over the lifecycle socket. Bead content is its `content` verb
    /// whether or not this reader joins lifecycle states (`lc_bin`).
    fn lc(&self) -> Result<spira_store::lc_call::LcClient, String> {
        if self.client.is_some() || self.lc_bin.is_some() {
            return crate::lifecycle::client(self.client.as_ref(), self.lc_bin.as_deref());
        }
        spira_store::lc_call::LcClient::configured()
    }

    /// Each row's state, from the lifecycle machine (sp-mve9i): one `spira-lc show` for a
    /// single row, one `spira-lc list` for a scan. A machine that cannot answer is an Err —
    /// the pass must not land on a state it could not read.
    fn join_states(&self, rows: &mut [BeadRow]) -> Result<(), String> {
        if rows.is_empty() || (self.lc_bin.is_none() && self.client.is_none()) {
            return Ok(());
        }
        let c = self.lc()?;
        let lc = if rows.len() == 1 {
            spira_store::lc_state::row_on(&c, &rows[0].id)?
                .into_iter()
                .collect()
        } else {
            let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
            spira_store::lc_state::list_ids_on(&c, &ids)?
        };
        let lc = spira_store::lc_state::index(lc);
        for r in rows.iter_mut() {
            r.state = lc
                .get(&r.id)
                .map(|x| x.state.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".into());
            r.express = lc.get(&r.id).is_some_and(|x| x.express);
            r.holds = lc.get(&r.id).map(|x| x.holds.clone()).unwrap_or_default();
            r.reason = lc.get(&r.id).and_then(|x| x.reason.clone());
            r.red = lc.get(&r.id).and_then(|x| {
                Some(crate::model::JudgedRed {
                    tip: x.tip.clone()?,
                    deny: x.red_deny.clone()?,
                })
            });
        }
        Ok(())
    }

    fn show_raw(&self, ids: &[String]) -> Result<String, String> {
        self.show_call(ids).map_err(|(_, why)| why)
    }

    /// `show_raw` with the store's exit code kept on failure (a fixture failure is exit 1).
    fn show_call(&self, ids: &[String]) -> Result<String, (i32, String)> {
        let fail = |rc: i32, why: String| (rc, why);
        if let Some(fx) = &self.fixture {
            let mut c = command("bdsim");
            c.arg(fx)
                .arg("show")
                .args(ids)
                .arg("--json")
                .stdin(Stdio::null());
            let (rc, so, _) = run_capture(c);
            return if rc == 0 {
                Ok(String::from_utf8_lossy(&so).into_owned())
            } else {
                Err(fail(rc, format!("bdsim exited {rc}")))
            };
        }
        // The store's `content show`, in-process over the lifecycle socket (no `bdq` child).
        let lc = self
            .lc()
            .map_err(|e| fail(spira_store::lc_call::CANNOT_TELL, e))?
            .within(std::time::Duration::from_secs(self.timeout));
        let mut argv: Vec<&str> = vec!["content", "show"];
        argv.extend(ids.iter().map(String::as_str));
        argv.push("--json");
        let (mut last, mut last_rc) = (String::new(), 1);
        for _try in 0..2 {
            let (rc, so, se) = crate::lifecycle::run(&lc, &argv);
            if rc == 0 {
                return Ok(so);
            }
            last = se;
            last_rc = rc;
            // A pooled connection the server already dropped: the query never ran, retrying
            // is as safe as the first attempt.
            if !last.contains("invalid connection") {
                break;
            }
        }
        Err((
            last_rc,
            format!("bd show failed: {}", last.lines().next().unwrap_or("")),
        ))
    }
}

/// Ids per `content show`: the service bounds each call, and one read of every id outran it.
const SHOW_CHUNK: usize = 25;
/// Halvings one chunk may take, so a store that answers nothing fails in a few calls, not one per id.
const MAX_HALVINGS: u32 = 3;

impl RealBeads {
    /// A chunk the store could not answer (exit 2, e.g. past its deadline) is read as two halves; one id that still
    /// times out is an error.
    fn show_into(
        &self,
        ids: &[String],
        out: &mut Vec<BeadRow>,
        halvings: u32,
    ) -> Result<(), String> {
        let raw = match self.show_call(ids) {
            Err((rc, _))
                if ids.len() > 1 && halvings > 0 && spira_store::lc_call::cannot_tell(rc) =>
            {
                let (a, b) = ids.split_at(ids.len() / 2);
                self.show_into(a, out, halvings - 1)?;
                return self.show_into(b, out, halvings - 1);
            }
            r => r.map_err(|(_, why)| why)?,
        };
        let v: serde_json::Value = serde_json::from_str(json_only(&raw))
            .map_err(|e| format!("bd show: not JSON ({e})"))?;
        let items = match v {
            serde_json::Value::Array(a) => a,
            o @ serde_json::Value::Object(_) => vec![o],
            _ => Vec::new(),
        };
        out.extend(
            items
                .iter()
                .filter_map(|i| BeadRow::from_json(i, &self.home_repo)),
        );
        Ok(())
    }
}

impl Beads for RealBeads {
    fn show(&self, ids: &[String]) -> Result<Vec<BeadRow>, String> {
        let mut out = Vec::new();
        for chunk in ids.chunks(SHOW_CHUNK) {
            self.show_into(chunk, &mut out, MAX_HALVINGS)?;
        }
        self.join_states(&mut out)?;
        Ok(out)
    }
    fn bead_lc_state(&self, id: &str) -> String {
        if self.lc_bin.is_none() && self.client.is_none() {
            return "-".into();
        }
        let Ok(c) = self.lc() else { return "-".into() };
        match spira_store::lc_state::row_on(&c, id) {
            Ok(Some(r)) if !r.state.is_empty() => r.state,
            _ => "-".into(),
        }
    }
    fn in_round(&self, id: &str) -> bool {
        if self.lc_bin.is_none() && self.client.is_none() {
            return false;
        }
        let Ok(c) = self.lc() else { return false };
        let (rc, so, _) = crate::lifecycle::run(&c, &["show", id]);
        rc == 0
            && crate::pr::delivery_of(so.trim().as_bytes()).is_some_and(|(state, _)| {
                spira_store::lc_state::DeliveryState::from_str(&state)
                    == Some(spira_store::lc_state::DeliveryState::Batched)
            })
    }
    fn context(&self, id: &str, now: i64) -> String {
        let Ok(raw) = self.show_raw(&[id.to_string()]) else {
            return format!("(could not read {id} — say so rather than pretend)");
        };
        let js = json_only(&raw);
        let Ok(v) = serde_json::from_str::<serde_json::Value>(js) else {
            return format!("(could not read {id} — say so rather than pretend)");
        };
        let item = match v {
            serde_json::Value::Array(a) => a.into_iter().next(),
            o @ serde_json::Value::Object(_) => Some(o),
            _ => None,
        };
        let Some(item) = item else {
            return "(could not read the bead — say so rather than pretend)".into();
        };
        let status = item
            .get("status")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let priority = item
            .get("priority")
            .and_then(|x| x.as_i64())
            .unwrap_or(9999);
        let created_at = item
            .get("created_at")
            .and_then(|x| x.as_str())
            .map(String::from);
        let title = item
            .get("title")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let labels: Vec<String> = item
            .get("labels")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let description = item
            .get("description")
            .and_then(|x| x.as_str())
            .map(String::from);
        let notes = item.get("notes").cloned();
        crate::ask::bead_context(
            id,
            &status,
            priority,
            created_at.as_deref(),
            &title,
            &labels,
            description.as_deref(),
            notes.as_ref(),
            now,
        )
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// git
// ──────────────────────────────────────────────────────────────────────────────

fn parse_image_check(out: &str) -> ImageCheck {
    match out.trim().split_once(' ') {
        None if out.trim() == "present" => ImageCheck::Present,
        Some(("absent", said)) => match said.trim().split_once(" executor=") {
            Some((tag, executor)) if !tag.is_empty() && !executor.is_empty() => {
                ImageCheck::ExecutorAbsent {
                    tag: tag.to_string(),
                    executor: executor.to_string(),
                }
            }
            None if !said.trim().is_empty() && !said.trim().starts_with("executor=") => {
                ImageCheck::Absent(said.trim().to_string())
            }
            _ => {
                ImageCheck::Unreadable(format!("unrecognised image-check answer {:?}", out.trim()))
            }
        },
        _ => ImageCheck::Unreadable(format!("unrecognised image-check answer {:?}", out.trim())),
    }
}

pub struct RealGit;

use spira_config::git_refs;
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether `refs/heads/<branch>` exists, from the ref files; None when git must be asked.
fn branch_in_files(repo: &Path, branch: &str) -> Option<bool> {
    let tips = git_refs::branch_tips(repo, &format!("refs/heads/{branch}"))?;
    Some(tips.iter().any(|(name, _)| name == branch))
}

fn git(repo: &Path) -> std::process::Command {
    let mut c = command("git");
    c.arg("-C").arg(repo).stdin(Stdio::null());
    c
}

/// Git calls that gave no exit status, or a `--merged` read that failed.
static UNANSWERED: AtomicU64 = AtomicU64::new(0);

fn unanswered() {
    UNANSWERED.fetch_add(1, Ordering::SeqCst);
}

fn git_ok(mut c: std::process::Command) -> bool {
    c.stdout(Stdio::null()).stderr(Stdio::null());
    let status = c.counted().status().ok().and_then(|s| s.code());
    if status.is_none() {
        unanswered();
    }
    status == Some(0)
}

fn git_out(c: std::process::Command) -> Option<String> {
    let (rc, so, _) = run_capture(c);
    if rc == -1 {
        unanswered();
    }
    if rc == 0 {
        Some(
            String::from_utf8_lossy(&so)
                .trim_end_matches('\n')
                .to_string(),
        )
    } else {
        None
    }
}

/// Only the branches directly under `spira/`, as the `refs/heads/spira/*` glob listed them: a nested
/// name (`spira/queue/<stamp>`, `spira/batcher-attr/...`) is never a bead, and asked of the bead store
/// it fails the whole read, blinding the pass to the repository (sp-veeeum, regressed by sp-07ykrd).
fn direct_spira_children(tips: Vec<(String, String)>) -> Vec<(String, String)> {
    tips.into_iter()
        .filter(|(name, _)| {
            name.strip_prefix("spira/")
                .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
        })
        .collect()
}

impl Git for RealGit {
    fn spira_refs(&self, repo: &Path) -> Vec<(String, String)> {
        if let Some(tips) = git_refs::branch_tips(repo, "refs/heads/spira/") {
            return direct_spira_children(tips);
        }
        let mut c = git(repo);
        c.args([
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            "refs/heads/spira/*",
        ]);
        git_out(c)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                l.split_once(' ')
                    .map(|(a, b)| (a.to_string(), b.to_string()))
            })
            .filter(|(a, b)| !a.is_empty() && !b.is_empty())
            .collect()
    }
    fn merged_spira_refs(&self, repo: &Path, base: &str) -> std::collections::HashSet<String> {
        let mut c = git(repo);
        c.args([
            "for-each-ref",
            "--merged",
            base,
            "--format=%(refname:short)",
            "refs/heads/spira/*",
        ]);
        let Some(out) = git_out(c) else {
            unanswered();
            return Default::default();
        };
        out.lines()
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    }
    fn unanswered(&self) -> u64 {
        UNANSWERED.load(Ordering::SeqCst)
    }
    fn branch_exists(&self, repo: &Path, branch: &str) -> bool {
        if let Some(exists) = branch_in_files(repo, branch) {
            return exists;
        }
        let mut c = git(repo);
        c.args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ]);
        git_ok(c)
    }
    fn rev_parse(&self, repo: &Path, rev: &str) -> Option<String> {
        if let Some(sha) = git_refs::sha_of(repo, rev) {
            return Some(sha);
        }
        let mut c = git(repo);
        c.args(["rev-parse", "--verify", "-q", rev]);
        git_out(c).filter(|s| !s.is_empty())
    }
    fn is_ancestor(&self, repo: &Path, a: &str, b: &str) -> bool {
        let mut c = git(repo);
        c.args(["merge-base", "--is-ancestor", a, b]);
        git_ok(c)
    }
    fn content_on_base(&self, repo: &Path, branch: &str, base: &str) -> bool {
        let Some(ahead) = self.count(repo, &format!("{base}..{branch}")) else {
            return false;
        };
        // An ancestor branch is landed: every commit is already reachable from the base.
        if self.is_ancestor(repo, branch, base) {
            return true;
        }
        if ahead == 0 {
            return false;
        }
        let mut c = git(repo);
        c.args([
            "-c",
            &format!("attr.tree={base}"),
            "merge-tree",
            "--write-tree",
            base,
            branch,
        ]);
        let Some(merged) = git_out(c) else {
            return false;
        };
        let merged = merged.lines().next().unwrap_or("").to_string();
        if merged.is_empty() {
            return false;
        }
        self.rev_parse(repo, &format!("{base}^{{tree}}"))
            .map(|t| t == merged)
            .unwrap_or(false)
    }
    fn count(&self, repo: &Path, range: &str) -> Option<u64> {
        let mut c = git(repo);
        c.args(["rev-list", "--count", range]);
        git_out(c).and_then(|s| s.trim().parse().ok())
    }
    /// lib.sh `landed`/`landed_sha`'s one search: `--grep` only narrows to candidates; the
    /// subject is what `land_verify::landed` trusts (law-a-matcher-reads-code-not-prose).
    fn log_grep(&self, repo: &Path, grep: &str, refs: &[String]) -> Option<String> {
        if refs.is_empty() {
            return None;
        }
        let mut c = git(repo);
        c.args(["log", "--format=%H%x09%s", &format!("--grep={grep}"), "-F"]);
        c.args(refs);
        git_out(c)
    }
    fn merge_base(&self, repo: &Path, a: &str, b: &str) -> Option<String> {
        let mut c = git(repo);
        c.args(["merge-base", a, b]);
        git_out(c).map(|s| s.trim().to_string())
    }
    fn changed_paths(&self, repo: &Path, from: &str, to: &str) -> Option<Vec<String>> {
        let mut c = git(repo);
        c.args(["diff", "--name-only", "--no-renames", from, to]);
        git_out(c).map(|s| s.lines().map(str::to_string).collect())
    }
    fn read_at(&self, repo: &Path, rev: &str, path: &str) -> Result<Option<String>, String> {
        let mut c = git(repo);
        c.args(["ls-tree", "--name-only", rev, "--", path]);
        let listed = git_out(c).ok_or_else(|| format!("git ls-tree {rev} -- {path} failed"))?;
        if listed.is_empty() {
            return Ok(None);
        }
        let mut c = git(repo);
        c.args(["show", &format!("{rev}:{path}")]);
        git_out(c)
            .map(Some)
            .ok_or_else(|| format!("{path} on {rev} could not be read"))
    }
    fn brief_at(&self, repo: &Path, rev: &str) -> Result<Option<String>, String> {
        spira_config::change_pass::read_brief(rev, |args| {
            let mut c = git(repo);
            c.args(args);
            git_out(c).ok_or_else(|| format!("git {}", args[0]))
        })
    }
    fn log_subjects(&self, repo: &Path, range: &str, paths: &[&str]) -> Option<String> {
        let mut c = git(repo);
        c.args(["log", "--format=%s", range]);
        if !paths.is_empty() {
            c.arg("--");
            c.args(paths);
        }
        git_out(c)
    }
    fn commit_body(&self, repo: &Path, sha: &str) -> Option<String> {
        let mut c = git(repo);
        c.args(["log", "-1", "--format=%B", &format!("{sha}^{{commit}}")]);
        git_out(c)
    }
    fn fetch(&self, repo: &Path, remote: &str) {
        let mut c = git(repo);
        c.args(["fetch", "-q", "--no-write-fetch-head", remote]);
        let _ = git_ok(c);
    }
    fn tree_ok(&self, tree: &Path) -> bool {
        tree.join(".git").exists()
    }
    fn tree_add_detached(&self, repo: &Path, tree: &Path, at: &str) {
        if let Some(d) = tree.parent() {
            let _ = fs::create_dir_all(d);
        }
        let mut c = git(repo);
        c.args(["worktree", "add", "-q", "--detach"])
            .arg(tree)
            .arg(at);
        let _ = git_ok(c);
    }
    fn tree_on_landing(&self, tree: &Path, base: &str) -> bool {
        git_refs::head_branch(tree).as_deref() == Some("landing")
            && git_refs::head_sha(tree)
                .is_some_and(|head| git_refs::sha_of(tree, base) == Some(head))
    }
    fn tree_checkout_landing(&self, tree: &Path, base: &str) -> bool {
        let mut c = git(tree);
        c.args(["checkout", "-q", "-B", "landing", base]);
        git_ok(c)
    }
    fn tree_merge(
        &self,
        tree: &Path,
        subject: &str,
        branch: &str,
        name: &str,
        email: &str,
    ) -> Result<(), String> {
        let mut c = git(tree);
        c.arg("-c")
            .arg(format!("user.name={name}"))
            .arg("-c")
            .arg(format!("user.email={email}"));
        c.args(["merge", "--no-edit", "-q", "-m", subject, branch]);
        if git_ok(c) {
            return Ok(());
        }
        let mut d = git(tree);
        d.args(["diff", "--name-only", "--diff-filter=U"]);
        let files = git_out(d)
            .unwrap_or_default()
            .split('\n')
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        self.tree_merge_abort(tree);
        Err(files)
    }
    fn tree_head(&self, tree: &Path) -> Option<String> {
        self.rev_parse(tree, "HEAD")
    }
    fn tree_reset_hard(&self, tree: &Path, to: &str) {
        let mut c = git(tree);
        c.args(["reset", "-q", "--hard", to]);
        let _ = git_ok(c);
    }
    fn tree_merge_abort(&self, tree: &Path) {
        let mut c = git(tree);
        c.args(["merge", "--abort"]);
        let _ = git_ok(c);
    }
    fn delete_branch(&self, repo: &Path, branch: &str) -> bool {
        let mut c = git(repo);
        c.env("SPIRA_REF_SANCTIONED", "1")
            .args(["branch", "-D", branch]);
        git_ok(c)
    }
    fn refs_matching(&self, repo: &Path, pattern: &str) -> Vec<String> {
        let mut c = git(repo);
        c.args(["for-each-ref", "--format=%(refname:short)", pattern]);
        git_out(c)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Harness programs
// ──────────────────────────────────────────────────────────────────────────────

pub struct RealTools {
    pub home: PathBuf,
    pub queue_bin: Option<PathBuf>,
    /// Exported to every child: testenv appends its container names here for `halt`.
    pub containers: Option<PathBuf>,
    /// gate.sh's host-wide admission pool (`$SPIRA_RUN/gate-admission`), probed before a
    /// concurrent gate starts (DESIGN.md §8 D14 (f)).
    pub admission: Option<PathBuf>,
    /// The gates the concurrent walk has started and not yet collected.
    pub pool: GatePool,
}

impl RealTools {
    pub fn new(
        home: PathBuf,
        queue_bin: Option<PathBuf>,
        containers: Option<PathBuf>,
        admission: Option<PathBuf>,
    ) -> RealTools {
        RealTools {
            home,
            queue_bin,
            containers,
            admission,
            pool: GatePool::new(&crate::util::GATE_CHILDREN),
        }
    }
}

/// Gates running concurrently (D14): each is spawned on the calling thread — so its pid is
/// registered for SIGTERM forwarding before `start` returns — and waited on by a thread of
/// its own, which sends (ticket, status, transcript) back when it exits.
pub struct GatePool {
    tx: std::sync::mpsc::Sender<(u64, i32, String)>,
    rx: std::sync::mpsc::Receiver<(u64, i32, String)>,
    next: std::cell::Cell<u64>,
    running: std::cell::Cell<usize>,
    children: &'static crate::util::ChildSet,
}

impl GatePool {
    pub fn new(children: &'static crate::util::ChildSet) -> GatePool {
        let (tx, rx) = std::sync::mpsc::channel();
        GatePool {
            tx,
            rx,
            next: std::cell::Cell::new(1),
            running: std::cell::Cell::new(0),
            children,
        }
    }

    /// Start a prepared command (stdout and stderr into one capture, as `combined`).
    pub fn start(&self, c: std::process::Command) -> u64 {
        let ticket = self.next.get();
        self.next.set(ticket + 1);
        self.running.set(self.running.get() + 1);
        let tx = self.tx.clone();
        let fail = |e: String| {
            let _ = tx.send((ticket, -1, e));
        };
        let mut c = c;
        let Some((r, w)) = os_pipe() else {
            fail("cannot create a pipe for the gate".into());
            return ticket;
        };
        let Ok(w2) = w.try_clone() else {
            fail(String::new());
            return ticket;
        };
        c.stdout(Stdio::from(w))
            .stderr(Stdio::from(w2))
            .stdin(Stdio::null());
        let mut child = match c.counted().spawn() {
            Ok(ch) => ch,
            Err(e) => {
                fail(e.to_string());
                return ticket;
            }
        };
        // Our copies of the pipe's write end go with the Command: the reader sees EOF when
        // the gate (and every child of it holding the pipe) is done.
        drop(c);
        let pid = child.id() as i32;
        let children = self.children;
        children.insert(pid);
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut r = r;
            let _ = std::io::Read::read_to_end(&mut r, &mut buf);
            let st = child.wait();
            children.remove(pid);
            let rc = st.ok().and_then(|s| s.code()).unwrap_or(-1);
            let _ = tx.send((ticket, rc, String::from_utf8_lossy(&buf).into_owned()));
        });
        ticket
    }

    pub fn wait_any(&self) -> Option<(u64, i32, String)> {
        if self.running.get() == 0 {
            return None;
        }
        let got = self.rx.recv().ok()?;
        self.running.set(self.running.get() - 1);
        Some(got)
    }
}

/// Free slots among gate.sh's `slot.1.lock … slot.<par>.lock`, each probed with a
/// non-blocking flock released at once. A missing pool directory is an idle pool.
pub fn admission_free(dir: &Path, par: usize) -> usize {
    use std::os::unix::io::AsRawFd;
    if !dir.is_dir() {
        return par;
    }
    (1..=par)
        .filter(|k| {
            let Ok(f) = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(dir.join(format!("slot.{k}.lock")))
            else {
                return false;
            };
            // RELEASED BY LOCK_UN, NEVER BY THE CLOSE. A flock belongs to the open file
            // description, and closing `f` releases it only if no other process holds a copy.
            // Any thread of this process that forks while the probe holds the lock (every
            // child starts through `util::command`, whose pre_exec forces a real fork) gives
            // the child a copy that lives until it execs, and for that window the slot reads
            // held to gate.sh's admission and to the next probe. LOCK_UN drops the lock on the
            // description itself, however many copies of it exist.
            let fd = f.as_raw_fd();
            let free = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) == 0 };
            if free {
                unsafe { libc::flock(fd, libc::LOCK_UN) };
            }
            free
        })
        .count()
}

fn combined(c: std::process::Command) -> (i32, String) {
    // stdout and stderr interleaved into one capture, as `2>&1` did.
    let mut c = c;
    let (r, w) = match os_pipe() {
        Some(p) => p,
        None => {
            let (rc, so, se) = run_capture(c);
            let mut s = String::from_utf8_lossy(&so).into_owned();
            s.push_str(&String::from_utf8_lossy(&se));
            return (rc, s);
        }
    };
    let w2 = match w.try_clone() {
        Ok(w2) => w2,
        Err(_) => return (-1, String::new()),
    };
    c.stdout(Stdio::from(w))
        .stderr(Stdio::from(w2))
        .stdin(Stdio::null());
    let mut child = match c.counted().spawn() {
        Ok(ch) => ch,
        Err(e) => return (-1, e.to_string()),
    };
    drop(c);
    crate::util::CURRENT_CHILD.store(child.id() as i32, std::sync::atomic::Ordering::SeqCst);
    let mut buf = Vec::new();
    let mut r = r;
    let _ = std::io::Read::read_to_end(&mut r, &mut buf);
    let st = child.wait();
    crate::util::CURRENT_CHILD.store(0, std::sync::atomic::Ordering::SeqCst);
    let rc = st.ok().and_then(|s| s.code()).unwrap_or(-1);
    (rc, String::from_utf8_lossy(&buf).into_owned())
}

fn os_pipe() -> Option<(fs::File, fs::File)> {
    use std::os::unix::io::FromRawFd;
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return None;
    }
    Some(unsafe { (fs::File::from_raw_fd(fds[0]), fs::File::from_raw_fd(fds[1])) })
}

impl RealTools {
    fn with_env(&self, c: &mut std::process::Command) {
        if let Some(p) = &self.containers {
            c.env("SPIRA_LANDING_CONTAINERS", p);
        }
    }
}

/// `testenv lint [--verify] <tip> <repo>`, as both the pass and `queue` run it.
pub fn lint_command(tip: &str, repo: &Path, verify: bool) -> Result<std::process::Command, String> {
    // FORK-EDGE: machine leg testenv (lint)
    let mut c = std::process::Command::new(spira_config::release_env::tool("testenv")?);
    c.arg("lint");
    if verify {
        c.arg("--verify");
    }
    c.arg(tip).arg(repo);
    Ok(c)
}

pub fn executable(p: &Path) -> bool {
    fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

impl RealTools {
    fn gate_command(
        &self,
        branch: &str,
        repo: &str,
        lock_wait: &str,
        bead: &str,
    ) -> std::process::Command {
        let mut c = command("gate.sh");
        c.arg(branch)
            .arg(repo)
            .env("SPIRA_GATE_LOCK_WAIT", lock_wait)
            .env("SPIRA_GATE_BEAD", bead);
        self.with_env(&mut c);
        c
    }
}

impl Tools for RealTools {
    fn review_start(&self, repo: &str, bead: &str, tip: &str) {
        if let Err(e) = crate::review::start(repo, bead, tip) {
            eprintln!("landing-pass: no test review started for {bead} at {tip}: {e}");
        }
    }
    fn review_look(&self, bead: &str, tip: &str) -> Option<gate::test_review::record::Record> {
        crate::review::look(bead, tip)
    }
    fn review_wait(
        &self,
        bead: &str,
        tip: &str,
        until: u64,
    ) -> Option<gate::test_review::record::Record> {
        crate::review::wait(bead, tip, until)
    }
    fn review_end(&self, bead: &str, tip: &str, by: gate::test_review::record::EndedBy) {
        crate::review::end(bead, tip, by)
    }
    fn review_gate_passed(&self, bead: &str, tip: &str) {
        crate::review::gate_passed(bead, tip)
    }
    fn review_keep(&self, rec: &gate::test_review::record::Record) {
        crate::review::keep(rec)
    }
    fn judge_refutation(
        &self,
        ask: &gate::ports::RefuteAsk,
    ) -> Result<gate::ports::Refuted, String> {
        crate::review::judge(ask)
    }
    fn wrong_send_back_counted(&self) {
        crate::telemetry::wrong_send_back(&crate::telemetry::sink());
    }
    fn deny_list(&self) -> Result<String, String> {
        spira_config::unit_tier::registry_deny_list(unix_now())
    }
    fn pressure(&self) -> String {
        pressure_in(Path::new(system_paths::PROC_PRESSURE))
    }
    fn image_check(&self, repo: &str, tree: &Path, rev: &str) -> ImageCheck {
        let round_vm = match spira_config::release_env::tool("round-vm") {
            Ok(r) => r,
            Err(e) => return ImageCheck::Unreadable(e),
        };
        // batch-job: git archive and a tag computation, hang-guarded at 60 s
        // FORK-EDGE: machine leg round-vm (image-check)
        match std::process::Command::new("timeout")
            .args([
                "60",
                round_vm.as_str(),
                "image-check",
                "--repo",
                repo,
                "--tree",
            ])
            .arg(tree)
            .args(["--rev", rev])
            .stdin(Stdio::null())
            .counted()
            .output()
        {
            Ok(o) if o.status.code() == Some(0) => {
                parse_image_check(&String::from_utf8_lossy(&o.stdout))
            }
            Ok(o) => ImageCheck::Unreadable(String::from_utf8_lossy(&o.stderr).trim().to_string()),
            Err(e) => ImageCheck::Unreadable(format!("cannot run round-vm: {e}")),
        }
    }
    fn lint(&self, tip: &str, repo: &Path) -> (i32, String) {
        match lint_command(tip, repo, false) {
            Ok(mut c) => {
                self.with_env(&mut c);
                combined(c)
            }
            Err(e) => (2, e),
        }
    }
    fn gate(&self, branch: &str, repo: &str, lock_wait: &str, bead: &str) -> (i32, String) {
        combined(self.gate_command(branch, repo, lock_wait, bead))
    }
    fn gate_start(&self, branch: &str, repo: &str, lock_wait: &str, bead: &str) -> u64 {
        self.pool
            .start(self.gate_command(branch, repo, lock_wait, bead))
    }
    fn gate_wait_any(&self) -> Option<(u64, i32, String)> {
        self.pool.wait_any()
    }
    fn gate_slots_free(&self, par: usize) -> Option<usize> {
        self.admission.as_ref().map(|d| admission_free(d, par))
    }
    fn gate_cancel(&self, bead: &str, why: &str) -> (i32, String) {
        let mut c = command("gate");
        c.args(["cancel", bead, "--why", why]);
        self.with_env(&mut c);
        combined(c)
    }
    fn confine(
        &self,
        id: &str,
        branch: &str,
        repo: &Path,
        base: &str,
        labels: &str,
    ) -> (i32, String) {
        let mut c = command("confine.sh");
        c.arg(id).arg(branch).arg(repo).arg(base).arg(labels);
        let (rc, s) = combined(c);
        (rc, s.trim_end_matches('\n').to_string())
    }
    fn skew_refresh(&self, repo: &Path, flags: &[&str]) -> String {
        // `skew` is a compiled binary now (sp-yyk47), same bare-name PATH resolution.
        let mut c = command("skew");
        c.arg("refresh").arg(repo).args(flags);
        combined(c).1.trim_end_matches('\n').to_string()
    }
    fn ensure(&self, script: &Path) -> Vec<String> {
        // A bare name is a launcher-PATH program; a path is run as itself, by bash only if `*.sh`.
        let c = if script.components().count() == 1 {
            command(script)
        } else {
            if !executable(script) {
                return vec![format!(
                    "landing: {} is not an executable file — not run",
                    script.display()
                )];
            }
            if script.extension().is_some_and(|e| e == "sh") {
                // FORK-EDGE: an installed ensure script (systemd/), run by bash because it is *.sh; needs the
                // install crate's unit ensure as a library to become in-process.
                let mut c = command("bash");
                c.arg(script);
                c
            } else {
                command(script)
            }
        };
        combined(c).1.lines().map(String::from).collect()
    }
    fn rebase_stale(&self, id: &str, repo: &str) -> i32 {
        // rebase-stale, by name on the launcher's PATH (sp-gypjk); a failed spawn is rc 3.
        let mut c = command("rebase-stale");
        c.arg(id).arg(repo).env("SPIRA_HOME", &self.home);
        self.with_env(&mut c);
        match combined(c).0 {
            r @ 0..=2 => r,
            _ => 3,
        }
    }
    fn forge_pr_state(&self, repo: &Path, selector: &str) -> Option<String> {
        let mut c = command("forge");
        c.arg("pr-state")
            .arg(repo)
            .arg(selector)
            .stdin(Stdio::null());
        let (rc, so, _) = run_capture(c);
        if rc == 0 {
            Some(String::from_utf8_lossy(&so).trim().to_string())
        } else {
            None
        }
    }
    fn forge_pr_create(
        &self,
        repo: &Path,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Option<u64> {
        let mut c = command("forge");
        c.arg("pr-create").arg(repo).arg(head).arg(base).arg(title);
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = c.counted().spawn().ok()?;
        if let Some(mut si) = child.stdin.take() {
            use std::io::Write;
            let _ = si.write_all(body.as_bytes());
        }
        let out = child.wait_with_output().ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    fn forge_pr_list_open(&self, repo: &Path) -> Vec<(u64, String)> {
        let mut c = command("forge");
        c.arg("pr-list-open").arg(repo).stdin(Stdio::null());
        let (rc, so, _) = run_capture(c);
        if rc != 0 {
            return Vec::new();
        }
        String::from_utf8_lossy(&so)
            .lines()
            .filter_map(|l| {
                let (n, br) = l.split_once(' ')?;
                Some((n.trim().parse().ok()?, br.to_string()))
            })
            .collect()
    }
    fn forge_pr_mergeability(&self, repo: &Path, selector: &str) -> Option<String> {
        let mut c = command("forge");
        c.arg("pr-mergeability")
            .arg(repo)
            .arg(selector)
            .stdin(Stdio::null());
        let (rc, so, _) = run_capture(c);
        if rc == 0 {
            Some(String::from_utf8_lossy(&so).trim().to_string())
        } else {
            None
        }
    }
    fn forge_pr_red(&self, repo: &Path, selector: &str) -> Option<crate::ports::PrRed> {
        let mut c = command("forge");
        c.arg("pr-red").arg(repo).arg(selector).stdin(Stdio::null());
        let (rc, so, _) = run_capture(c);
        if rc != 0 {
            return None;
        }
        crate::ports::PrRed::parse(&String::from_utf8_lossy(&so))
    }
    fn forge_pr_automerge(&self, repo: &Path, selector: &str) -> Result<(), String> {
        let mut c = command("forge");
        c.arg("pr-automerge")
            .arg(repo)
            .arg(selector)
            .stdin(Stdio::null());
        let (rc, so, _) = run_capture(c);
        arm_answer(rc, &so)
    }
}

fn arm_answer(rc: i32, stdout: &[u8]) -> Result<(), String> {
    if rc == 0 {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(stdout).trim().to_string())
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Liveness and time
// ──────────────────────────────────────────────────────────────────────────────

pub struct RealProcs {
    pub run: PathBuf,
}

pub fn pid_alive(pid: &str) -> bool {
    let pid = pid.trim();
    !pid.is_empty()
        && pid.chars().all(|c| c.is_ascii_digit())
        && Path::new(&format!("{}/{pid}", system_paths::PROC)).is_dir()
}

impl Procs for RealProcs {
    /// A thin wrapper onto `hel::reap::holder_alive` — the destruction chokepoint's own
    /// canonical implementation (sp-9envm) — rather than this crate's own copy (wave 4.23,
    /// sp-0ffox: "holder_alive is reached through hel's library"). ONE holder-liveness
    /// predicate in the whole tree, not landing-pass's own second one.
    fn holder_alive(&self, id: &str) -> bool {
        hel::reap::holder_alive(&self.run, id)
    }
}

pub struct RealClock;

impl Clock for RealClock {
    fn now(&self) -> u64 {
        unix_now()
    }
    fn sleep(&self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
}

#[cfg(test)]
mod ref_read_tests {
    use super::*;

    #[test_id(tuum97b)]
    #[test]
    fn tips_existence_and_a_ref_name_are_answered_from_the_ref_files() {
        let t = testkit::TempDir::new("landing-pass-ref-files");
        let (tip, base) = ("a".repeat(40), "b".repeat(40));
        let dotgit = t.path().join(".git");
        for (name, sha) in [
            ("refs/heads/spira/sp-a", &tip),
            ("refs/remotes/origin/main", &base),
        ] {
            fs::create_dir_all(dotgit.join(name).parent().unwrap()).unwrap();
            fs::write(dotgit.join(name), format!("{sha}\n")).unwrap();
        }
        fs::write(dotgit.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(
            RealGit.spira_refs(t.path()),
            vec![("spira/sp-a".to_string(), tip)]
        );
        assert!(RealGit.branch_exists(t.path(), "spira/sp-a"));
        assert!(!RealGit.branch_exists(t.path(), "spira/sp-b"));
        assert_eq!(
            branch_in_files(t.path(), "spira/sp-b"),
            Some(false),
            "absence needs no git"
        );
        assert_eq!(
            branch_in_files(t.path(), "spira/sp"),
            Some(false),
            "a prefix of a branch is not that branch"
        );
        assert_eq!(
            RealGit.rev_parse(t.path(), "refs/remotes/origin/main"),
            Some(base)
        );
    }

    #[test_id(tr8ufri)]
    #[test]
    fn nested_spira_refs_are_not_listed_as_beads() {
        let t = testkit::TempDir::new("landing-pass-nested-refs");
        let tip = "a".repeat(40);
        let dotgit = t.path().join(".git");
        for name in [
            "refs/heads/spira/sp-a",
            "refs/heads/spira/queue/20261013T075150Z",
            "refs/heads/spira/batcher-attr/x/y",
        ] {
            fs::create_dir_all(dotgit.join(name).parent().unwrap()).unwrap();
            fs::write(dotgit.join(name), format!("{tip}\n")).unwrap();
        }
        fs::write(dotgit.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(
            RealGit.spira_refs(t.path()),
            vec![("spira/sp-a".to_string(), tip)],
            "only direct children of spira/ are bead branches"
        );
    }
}

#[cfg(test)]
mod unanswered_tests {
    use super::*;

    #[test_id(trapo0t)]
    #[test]
    fn a_git_that_never_ran_is_counted_as_unanswered() {
        let before = RealGit.unanswered();
        let missing = || std::process::Command::new(system_paths::NONEXISTENT);
        assert!(!git_ok(missing()));
        assert_eq!(git_out(missing()), None);
        assert!(RealGit.unanswered() >= before + 2);
    }
}

#[cfg(test)]
mod holder_alive_tests {
    use super::*;

    // The liveness predicates live in hel::reap; this confirms RealProcs reaches them.
    #[test_id(t18mx1r)]
    #[test]
    fn holder_alive_checks_the_hold_pidfile_by_pid_only() {
        let run = testkit::TempDir::new("landing-pass-holder-alive");
        std::fs::write(run.join("hold-sp-h1.pid"), std::process::id().to_string()).unwrap();
        let procs = RealProcs {
            run: run.to_path_buf(),
        };
        assert!(procs.holder_alive("sp-h1"));
        assert!(!procs.holder_alive("sp-h2"));
    }

    #[test_id(thp55i3)]
    #[test]
    fn holder_alive_requires_a_running_lease_for_an_dwarf_pidfile() {
        let run = testkit::TempDir::new("landing-pass-holder-alive-dwarf");
        std::fs::write(
            run.join("dwarf-builder-sp-a1.pid"),
            std::process::id().to_string(),
        )
        .unwrap();
        let procs = RealProcs {
            run: run.to_path_buf(),
        };
        assert!(
            !procs.holder_alive("sp-a1"),
            "a live pid with no lease must not count"
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        std::fs::write(
            run.join("dwarf-builder-sp-a1.lease"),
            (now + 60).to_string(),
        )
        .unwrap();
        assert!(procs.holder_alive("sp-a1"));
    }
}

#[cfg(test)]
mod vtime_tests {
    use super::*;
    use crate::ports::Clock;

    #[test_id(tc2v38y)]
    #[test]
    fn real_clock_honours_spira_now() {
        let got = spira_config::vtime::with_now_for_test(1_900_000_000, || RealClock.now());
        assert_eq!(got, 1_900_000_000);
    }
}

#[cfg(test)]
mod mail_refusal_tests {
    use super::*;

    #[test_id(t2kwmie)]
    #[test]
    fn the_class_window_runs_from_the_anchor_file() {
        let d = crate::testutil::tmpdir("mail");
        let f = d.join("since");
        assert!(!class_window_closed(&f, 0, u64::MAX));
        std::fs::write(&f, "").unwrap();
        let mtime = std::fs::metadata(&f)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert!(!class_window_closed(&f, 3600, mtime + 10));
        assert!(class_window_closed(&f, 3600, mtime + 3600));
    }
}

#[cfg(test)]
mod store_tests {
    use super::*;
    use crate::lifecycle::{Lc, RealLc};
    use crate::ports::{Beads, Lib};
    use spira_store::lc_call::{LcClient, Reply, Transport};
    use std::sync::{Arc, Mutex};

    /// The store as a scripted socket: every argv recorded, each answered by `reply`.
    struct Store {
        seen: Mutex<Vec<String>>,
        reply: fn(&[String]) -> (i32, String),
    }

    impl Transport for Store {
        fn exchange(
            &self,
            argv: &[String],
            _stdin: Option<&str>,
            _d: std::time::Duration,
        ) -> Result<Reply, String> {
            self.seen.lock().unwrap().push(argv.join(" "));
            let (code, out) = (self.reply)(argv);
            Ok(Reply {
                code,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    fn store(reply: fn(&[String]) -> (i32, String)) -> (Arc<Store>, LcClient) {
        let s = Arc::new(Store {
            seen: Mutex::new(Vec::new()),
            reply,
        });
        (s.clone(), LcClient::over(s, true))
    }

    fn beads(c: &LcClient) -> RealBeads {
        RealBeads {
            home: PathBuf::from(system_paths::NONEXISTENT),
            timeout: 5,
            home_repo: "spira".into(),
            fixture: None,
            lc_bin: None,
            client: Some(c.clone()),
        }
    }

    #[test_id(tbj730v)]
    #[test]
    fn a_bead_whose_delivery_is_batched_is_in_a_round_and_any_other_is_not() {
        let (_, c) = store(|a| {
            match a.join(" ").as_str() {
            "show sp-a" => (0, "{\"bead\":{\"bead_id\":\"sp-a\",\"state\":\"SUBMITTED\"},\"delivery\":{\"state\":\"BATCHED\",\"version\":3}}".into()),
            "show sp-b" => (0, "{\"bead\":{\"bead_id\":\"sp-b\",\"state\":\"SUBMITTED\"},\"delivery\":{\"state\":\"QUEUED\",\"version\":1}}".into()),
            "show sp-c" => (0, "{\"bead\":{\"bead_id\":\"sp-c\",\"state\":\"SUBMITTED\"},\"delivery\":null}".into()),
            _ => (1, String::new()),
        }
        });
        let b = beads(&c);
        assert!(b.in_round("sp-a"));
        assert!(!b.in_round("sp-b"));
        assert!(!b.in_round("sp-c"));
        assert!(!b.in_round("sp-gone"));
    }

    #[test_id(tjwyu07)]
    #[test]
    fn the_bead_read_and_its_state_are_the_stores_verbs_in_process() {
        let (s, c) = store(|a| match a.join(" ").as_str() {
            "content show sp-a --json" => (
                0,
                "[{\"id\":\"sp-a\",\"title\":\"t\",\"status\":\"open\",\"labels\":[]}]".into(),
            ),
            "show sp-a" => (
                0,
                "{\"bead\":{\"bead_id\":\"sp-a\",\"state\":\"SUBMITTED\"}}".into(),
            ),
            _ => (1, String::new()),
        });
        let rows = beads(&c).show(&["sp-a".into()]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, "SUBMITTED");
        assert_eq!(
            *s.seen.lock().unwrap(),
            vec!["content show sp-a --json", "show sp-a"]
        );
    }

    #[test_id(t7rep2w)]
    #[test]
    fn the_stores_tip_and_deny_list_of_a_red_are_the_beads_red() {
        let (_, c) = store(|a| {
            match a.join(" ").as_str() {
            "content show sp-a --json" => (0, "[{\"id\":\"sp-a\",\"title\":\"t\",\"status\":\"open\",\"labels\":[]}]".into()),
            "show sp-a" => (0, "{\"bead\":{\"bead_id\":\"sp-a\",\"state\":\"REWORK\",\"tip\":\"t1\",\"red_deny\":\"d1\"}}".into()),
            _ => (1, String::new()),
        }
        });
        let rows = beads(&c).show(&["sp-a".into()]).unwrap();
        assert_eq!(
            rows[0].red,
            Some(crate::model::JudgedRed {
                tip: "t1".into(),
                deny: "d1".into()
            })
        );
    }

    #[test_id(tys9soo)]
    #[test]
    fn a_read_of_many_beads_the_service_cuts_short_is_read_in_smaller_parts() {
        let ids: Vec<String> = (0..240).map(|i| format!("sp-{i}")).collect();
        let (s, c) = store(|a| {
            if a[0] == "content" {
                let n = a.len() - 3;
                if n > 8 {
                    return (2, "cannot tell: deadline".into());
                }
                let rows: Vec<String> = a[2..2 + n]
                    .iter()
                    .map(|i| {
                        format!(
                            "{{\"id\":\"{i}\",\"title\":\"t\",\"status\":\"open\",\"labels\":[]}}"
                        )
                    })
                    .collect();
                return (0, format!("[{}]", rows.join(",")));
            }
            (0, "[]".into())
        });
        let rows = beads(&c).show(&ids).unwrap();
        let got: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(got, ids.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(s
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("content show") && l.split(' ').count() <= 11));
    }

    #[test_id(tgwkd65)]
    #[test]
    fn a_store_that_answers_no_bead_read_fails_in_a_few_calls() {
        let ids: Vec<String> = (0..240).map(|i| format!("sp-{i}")).collect();
        let (s, c) = store(|_| (2, "cannot tell: deadline".into()));
        beads(&c).show(&ids).unwrap_err();
        assert!(s.seen.lock().unwrap().len() <= 8);
    }

    #[test_id(t4648w3)]
    #[test]
    fn a_bead_read_that_answers_no_json_is_an_error_not_no_beads() {
        let (_s, c) = store(|a| {
            if a[0] == "content" {
                (0, "warning: slow store\n".into())
            } else {
                (1, String::new())
            }
        });
        let e = beads(&c).show(&["sp-a".into()]).unwrap_err();
        assert!(e.contains("not JSON"), "{e}");
    }

    #[cfg(feature = "integration")]
    #[test_id(tvk92ke)]
    #[test]
    fn a_no_verdict_is_published_retained_for_its_bead_and_a_pass_publishes_it_empty() {
        let t = testkit::TempDir::new("noverdict-topic");
        let broker = testkit::broker::Broker::up();
        let bus = spira_pub::report::Bus::At(broker.socket().to_path_buf());
        let out = Reporter::stdout(None);
        let (_s, c) = store(|_| (0, String::new()));
        let lib = RealLib {
            seam: SeamRunner {
                home: t.path().to_path_buf(),
                out: &out,
            },
            s: Settings::for_run(t.path().to_path_buf()),
            beads: beads(&c),
            bus: bus.clone(),
        };

        lib.noverdict("sp-a", "spira/sp-a", "spira", "conflict", "NO_VERDICT", "");

        assert!(
            t.path().join("noverdict/spira-sp-a-conflict").is_file(),
            "positive control: the counter was written"
        );
        let held = broker.retained("gate/+/+/noverdict");
        assert_eq!(held.len(), 1, "{held:?}");
        assert_eq!(held[0].0, "gate/spira/sp-a/noverdict");
        let value: serde_json::Value = serde_json::from_str(&held[0].1).unwrap();
        assert_eq!(
            (value["reason"].as_str(), value["count"].as_u64()),
            (Some("conflict"), Some(1)),
            "{value}"
        );

        let files = crate::records::Files::new(t.path());
        files.clear_noverdict(&bus, "spira", "sp-a", "spira/sp-a");
        assert_eq!(broker.retained("gate/+/+/noverdict"), []);

        lib.noverdict("sp-a", "spira/sp-a", "spira", "budget", "NO_VERDICT", "");
        let held = broker.retained("gate/+/+/noverdict");
        assert_eq!(
            held.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(),
            ["gate/spira/budget/noverdict"],
            "a host-wide streak is its class's, which no one bead's pass lifts"
        );
    }

    #[test_id(tvwjyx6)]
    #[test]
    fn a_delivery_goes_to_the_store_and_a_refusal_is_reported_not_swallowed() {
        let (s, c) = store(|a| match (a[0].as_str(), a.get(1).map(String::as_str)) {
            ("deliver", _) => (2, "usage: spira-lc show <bead-id> | …".into()),
            ("show", Some("sp-a")) => (
                0,
                r#"{"bead":{"bead_id":"sp-a","state":"CERTIFIED","version":3},"delivery":null}"#
                    .into(),
            ),
            ("show", _) => (
                0,
                r#"{"bead":{"bead_id":"sp-b","state":"SUBMITTED","version":4},"delivery":null}"#
                    .into(),
            ),
            ("event", _) => (0, String::new()),
            _ => (0, String::new()),
        });
        let t = testkit::TempDir::new("landing-pass-deliver");
        let out = Reporter::capture(None);
        let st = Settings::for_run(t.path().to_path_buf());
        let lib = RealLib {
            seam: SeamRunner {
                home: t.path().to_path_buf(),
                out: &out,
            },
            s: st,
            beads: beads(&c),
            bus: spira_pub::report::Bus::Off,
        };
        lib.deliver_delivered("sp-a", "abc");
        assert!(!lib.deliver_pr_merged(Path::new("r"), "sp-b", "spira/sp-b", "def"));
        lib.note("sp-a", "a note");
        let seen = s.seen.lock().unwrap().clone();
        assert!(seen.iter().all(|l| !l.starts_with("deliver")), "{seen:?}");
        let sent = r#"event bead sp-a --expect CERTIFIED --version 3 --actor landing.sh --kind {"ContentOnBase":{"proof":"ancestry:abc"}}"#;
        assert_eq!(
            seen.iter().filter(|l| l.as_str() == sent).count(),
            1,
            "{seen:?}"
        );
        assert!(
            !seen.iter().any(|l| l.starts_with("event delivery")),
            "{seen:?}"
        );
        assert!(
            out.lines()
                .iter()
                .any(|l| l.contains("sp-b: LIFECYCLE: spira-lc deliver pr-merged did not happen")),
            "{:?}",
            out.lines()
        );
    }

    #[test_id(tr6lr9s)]
    #[test]
    fn a_bead_whose_tip_is_on_base_is_recorded_as_a_content_on_base_event() {
        let proof = "settle-landed:abc ancestor-of:refs/heads/local/main@def";
        let (s, c) = store(|a| match a[0].as_str() {
            "content-on-base" => (2, "usage: spira-lc show <bead-id> | …".into()),
            "show" => (
                0,
                r#"{"bead":{"bead_id":"sp-a","state":"SUBMITTED","version":7},"delivery":null}"#
                    .into(),
            ),
            "event" => (0, String::new()),
            _ => (2, "cannot tell".into()),
        });
        let t = testkit::TempDir::new("landing-pass-cob");
        let out = Reporter::capture(None);
        let lib = RealLib {
            seam: SeamRunner {
                home: t.path().to_path_buf(),
                out: &out,
            },
            s: Settings::for_run(t.path().to_path_buf()),
            beads: beads(&c),
            bus: spira_pub::report::Bus::Off,
        };
        assert!(lib.content_on_base("sp-a", proof));
        let seen = s.seen.lock().unwrap();
        let want = format!("event bead sp-a --expect SUBMITTED --version 7 --actor landing-pass --kind {{\"ContentOnBase\":{{\"proof\":\"{proof}\"}}}}");
        assert!(seen.contains(&want), "{seen:?}");
        assert!(
            !seen.iter().any(|l| l.starts_with("content-on-base")),
            "{seen:?}"
        );
    }

    #[test_id(trlahl0)]
    #[test]
    fn a_content_on_base_for_a_landed_row_sends_no_event_and_says_it_is_already_landed() {
        let (s, c) = store(|a| match a[0].as_str() {
            "show" => (
                0,
                r#"{"bead":{"bead_id":"sp-a","state":"LANDED","version":8},"delivery":null}"#
                    .into(),
            ),
            "event" => (3, "refused: Terminal".into()),
            _ => (2, "cannot tell".into()),
        });
        let t = testkit::TempDir::new("landing-pass-cob-landed");
        let out = Reporter::capture(None);
        let lib = RealLib {
            seam: SeamRunner {
                home: t.path().to_path_buf(),
                out: &out,
            },
            s: Settings::for_run(t.path().to_path_buf()),
            beads: beads(&c),
            bus: spira_pub::report::Bus::Off,
        };
        assert!(!lib.content_on_base("sp-a", "p"));
        let seen = s.seen.lock().unwrap();
        assert!(
            !seen.iter().any(|l| l.starts_with("event bead")),
            "{seen:?}"
        );
        let lines = out.lines();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("landing-pass: sp-a: already LANDED — no ContentOnBase sent")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("did not happen")),
            "{lines:?}"
        );
    }

    #[test_id(tpeotxf)]
    #[test]
    fn a_content_on_base_with_no_row_is_reported_and_false() {
        let (_s, c) = store(|_| (1, String::new()));
        let t = testkit::TempDir::new("landing-pass-cob-norow");
        let out = Reporter::capture(None);
        let lib = RealLib {
            seam: SeamRunner {
                home: t.path().to_path_buf(),
                out: &out,
            },
            s: Settings::for_run(t.path().to_path_buf()),
            beads: beads(&c),
            bus: spira_pub::report::Bus::Off,
        };
        assert!(!lib.content_on_base("sp-a", "p"));
        let lines = out.lines();
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.contains("content-on-base did not happen"))
                .count(),
            1,
            "{lines:?}"
        );
    }

    #[test_id(tg8hex5)]
    #[test]
    fn a_content_on_base_the_store_refuses_carries_the_stores_text_to_the_log() {
        let (_s, c) = store(|a| match a[0].as_str() {
            "show" => (
                0,
                r#"{"bead":{"bead_id":"sp-a","state":"SUBMITTED","version":7}}"#.into(),
            ),
            _ => (3, "version conflict".into()),
        });
        let t = testkit::TempDir::new("landing-pass-cob-refused");
        let out = Reporter::capture(None);
        let lib = RealLib {
            seam: SeamRunner {
                home: t.path().to_path_buf(),
                out: &out,
            },
            s: Settings::for_run(t.path().to_path_buf()),
            beads: beads(&c),
            bus: spira_pub::report::Bus::Off,
        };
        assert!(!lib.content_on_base("sp-a", "p"));
        assert!(
            out.lines()
                .iter()
                .any(|l| l.contains("did not happen") && l.contains("version conflict")),
            "{:?}",
            out.lines()
        );
    }

    #[test_id(tsnsw98)]
    #[test]
    fn the_lifecycle_waiting_read_and_certify_are_store_calls() {
        let (s, c) = store(|a| {
            match a[0].as_str() {
            "list" => (0, r#"[{"bead_id":"sp-a","repo":"r","tip":"t1"},{"bead_id":"sp-b","repo":"r","tip":""}]"#.into()),
            "certify" => (0, "certified\n".into()),
            _ => (2, "cannot tell".into()),
        }
        });
        let lc = RealLc {
            bin: None,
            client: Some(c),
        };
        assert_eq!(
            lc.waiting(),
            Ok(vec![crate::lifecycle::Waiting {
                repo: "r".into(),
                id: "sp-a".into(),
                tip: "t1".into()
            }])
        );
        assert_eq!(
            lc.certify("sp-a", "t", "pass", "d").as_deref(),
            Ok("certified")
        );
        let e = lc.resubmit_submitted("sp-a", "t").unwrap_err();
        assert!(e.contains("exited 2: cannot tell"), "{e}");
        assert_eq!(
            s.seen.lock().unwrap()[0],
            "list --state SUBMITTED,CERTIFIED"
        );
    }

    #[test_id(tyhjdmu)]
    #[test]
    fn the_back_off_owners_are_one_read_of_submitted_and_rework() {
        let (s, c) = store(|_| {
            (
                0,
                r#"[{"bead_id":"sp-a","state":"SUBMITTED"},{"bead_id":"sp-b","state":"REWORK"}]"#
                    .into(),
            )
        });
        let lc = RealLc {
            bin: None,
            client: Some(c),
        };
        assert_eq!(
            lc.submitted_or_rework(),
            Ok(vec!["sp-a".to_string(), "sp-b".to_string()])
        );
        assert_eq!(s.seen.lock().unwrap()[0], "list --state SUBMITTED,REWORK");
    }

    #[test_id(t3x0t45)]
    #[test]
    fn lifting_a_wait_is_the_stores_unhold_under_the_pass_as_actor() {
        let (s, c) = store(|a| {
            if a[0] == "unhold" {
                (0, "applied\n".into())
            } else {
                (2, "cannot tell".into())
            }
        });
        let lc = RealLc {
            bin: None,
            client: Some(c),
        };
        assert_eq!(lc.unhold("sp-a", "wait").as_deref(), Ok("applied"));
        assert_eq!(s.seen.lock().unwrap()[0], "unhold sp-a wait landing-pass");
    }
}

/// One `cpu|memory|io <psi line>` per line of the pressure files in `dir`.
pub(crate) fn pressure_in(dir: &Path) -> String {
    ["cpu", "memory", "io"]
        .iter()
        .filter_map(|k| {
            std::fs::read_to_string(dir.join(k)).ok().map(|t| {
                t.lines()
                    .map(|l| format!("{k} {l}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The labels that call a mender to the bead, and the repository it works in.
pub(crate) fn death_labels(s: &Settings, repo: &str) -> String {
    [s.scope_label.as_str(), s.mender_label.as_str()]
        .into_iter()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .chain([format!("repo:{repo}")])
        .collect::<Vec<_>>()
        .join(",")
}

/// The bead that calls a mender: its title and its body, which names the case as `spec:`.
pub(crate) fn death_call(
    case: &spira_config::gate_death::Case,
    case_path: &Path,
) -> (String, String) {
    let title = format!(
        "judge {}'s dead gate on {} at {}",
        case.repo, case.bead, case.tip
    );
    let body = format!(
        "{}'s certification gate died twice running on {} ({} at {}) and has judged nothing. Say whether the branch or the host killed it.\n\nspec: {}\nKind: {}\nDeadline: unix {}; an answer after it is not read.\nAnswer with `work mender death verdict <spec> branch|host|unsure --evidence <what you relied on>`, the diagnosis on stdin.\n",
        case.repo,
        case.bead,
        case.branch,
        case.tip,
        case_path.display(),
        spira_config::gate_death::CASE_KIND,
        case.deadline
    );
    (title, body)
}

pub(crate) fn incident_tune(f: &IncidentFiling, env: &mut incident::intake::Env) {
    env.reference = Some(f.reference.clone());
    env.cause = f.cause.clone();
    env.repo = Some(f.repo.clone());
    env.actor = Some("landing".into());
    env.kind = "bug".into();
    env.priority = "1".into();
    env.clear = Some(f.clear.clone());
}

#[cfg(test)]
mod death_call_tests {
    use super::*;

    #[test_id(ttx9rl9)]
    #[test]
    fn the_call_names_the_case_as_its_spec_and_carries_the_menders_labels() {
        let mut s = Settings::for_run(PathBuf::from("run"));
        s.mender_label = "judge-me".into();
        s.scope_label = "scope-x".into();
        assert_eq!(
            death_labels(&s, "dumpstar"),
            "scope-x,judge-me,repo:dumpstar"
        );
        s.scope_label = String::new();
        assert_eq!(death_labels(&s, "dumpstar"), "judge-me,repo:dumpstar");
        let path = spira_config::gate_death::case_path(Path::new("run"), "spira/sp-a", "t1");
        let case = spira_config::gate_death::Case {
            kind: spira_config::gate_death::CASE_KIND.into(),
            repo: "dumpstar".into(),
            branch: "spira/sp-a".into(),
            bead: "sp-a".into(),
            tip: "t1".into(),
            started: 1,
            deadline: 301,
            deaths: vec![],
            gate_runs: String::new(),
            sccache: String::new(),
        };
        let (title, body) = death_call(&case, &path);
        assert!(
            title.contains("sp-a") && title.contains("dumpstar"),
            "{title}"
        );
        assert!(
            body.lines()
                .any(|l| l == format!("spec: {}", path.display())),
            "{body}"
        );
        assert!(body.contains("work mender death verdict"), "{body}");
    }

    #[test_id(t0al2wa)]
    #[test]
    fn the_pressure_reading_is_each_files_lines_prefixed_by_its_resource() {
        let dir = testkit::TempDir::new("pressure-dir");
        std::fs::write(
            dir.join("cpu"),
            "some avg10=1.00 avg60=2.00 avg300=3.00 total=9\n",
        )
        .unwrap();
        std::fs::write(dir.join("io"), "some avg10=0.00 avg60=0.00 avg300=0.00 total=1\nfull avg10=4.00 avg60=5.00 avg300=6.00 total=2\n").unwrap();
        let got = pressure_in(dir.path());
        assert_eq!(
            got.lines().collect::<Vec<_>>(),
            vec![
                "cpu some avg10=1.00 avg60=2.00 avg300=3.00 total=9",
                "io some avg10=0.00 avg60=0.00 avg300=0.00 total=1",
                "io full avg10=4.00 avg60=5.00 avg300=6.00 total=2"
            ]
        );
        assert_eq!(pressure_in(&dir.join("absent")), "");
    }
}

#[cfg(test)]
mod incident_tests {
    use super::*;

    fn filing() -> IncidentFiling {
        IncidentFiling {
            clear: spira_store::incident::Clear::By(incident::clear::GATE_UNJUDGED.into()),
            cause: "gate-unjudged".into(),
            repo: "spira".into(),
            reference: "gate-unjudged:spira:deadline".into(),
            title: "t".into(),
            body: "b".into(),
        }
    }

    fn ops_matches(labels: &str, home: &Path) -> bool {
        use spira_config::runes::{bucket_match, rune_predicate, split_csv};
        let p = rune_predicate(home, "ops").expect("ops predicate");
        assert!(
            !p.labels.is_empty(),
            "the ops predicate resolved empty: {p:?}"
        );
        let have = split_csv(labels);
        let have: Vec<&str> = have.iter().map(String::as_str).collect();
        bucket_match(
            &have,
            &split_csv(&p.labels),
            &split_csv(&p.exclude_labels),
            &[],
            "ops",
        )
    }

    #[test_id(th3amfx)]
    #[test]
    fn the_base_red_incident_carries_the_labels_the_ops_predicate_matches() {
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let dir = testkit::TempDir::new("landing-pass-basered-labels");
        let runes = home.join("runes");
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_RUNES_DIR", runes.to_str().unwrap())],
        );
        let _g = testkit::env(&[
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_INCIDENT_LABELS", None),
            ("SPIRA_INCIDENT_LABEL", None),
            ("SPIRA_SCOPE_LABEL", None),
        ]);
        let f = crate::pass::base_red_filing("spira", "basefail:spira:test-x.sh", "t", "b");
        let mut env = incident::intake::Env::load().unwrap();
        incident_tune(&f, &mut env);
        assert!(
            ops_matches(&env.labels, &home),
            "ops cannot claim labels {:?}",
            env.labels
        );
        assert_eq!(env.cause, "base-suite-red");
        assert_eq!(
            env.clear,
            incident::clear::no_clear(),
            "a red base has no detector of the landing pass to see it end"
        );
        let personas: Vec<(String, String)> = spira_config::runes::rune_names(&home)
            .into_iter()
            .map(|n| {
                let l = spira_config::runes::rune_get(&home, &n, "RUNE_LABELS", "");
                (n, l)
            })
            .collect();
        let parts = bead::runes_partitions(&personas, "").join(" ");
        let labels = format!("{} repo:spira", env.labels.replace(',', " "));
        // literal-ok: the shipped no-loop label, as bead lint takes it
        let (n, defects) = bead::lint_judge(&labels, true, "bug", &parts, "no-loop");
        assert_eq!(n, 0, "{labels}: {defects:?}");
    }

    #[test_id(tf4g7u6)]
    #[test]
    fn the_unjudged_incident_carries_the_labels_the_ops_predicate_matches() {
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let dir = testkit::TempDir::new("landing-pass-unjudged-labels");
        let runes = home.join("runes");
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_RUNES_DIR", runes.to_str().unwrap())],
        );
        let _g = testkit::env(&[
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_INCIDENT_LABELS", None),
            ("SPIRA_INCIDENT_LABEL", None),
            ("SPIRA_SCOPE_LABEL", None),
        ]);
        let mut env = incident::intake::Env::load().unwrap();
        incident_tune(&filing(), &mut env);
        assert!(
            ops_matches(&env.labels, &home),
            "ops cannot claim labels {:?}",
            env.labels
        );
        assert_eq!(env.cause, "gate-unjudged");
        assert_eq!(
            env.clear,
            incident::clear::by(incident::clear::GATE_UNJUDGED)
        );
        assert_eq!(
            (
                env.actor.as_deref(),
                env.kind.as_str(),
                env.priority.as_str()
            ),
            (Some("landing"), "bug", "1")
        );
        assert_eq!(
            env.reference.as_deref(),
            Some("gate-unjudged:spira:deadline")
        );
    }
}

#[cfg(test)]
mod ensure_tests {
    use super::*;

    fn tools() -> RealTools {
        RealTools::new(PathBuf::new(), None, None, None)
    }

    fn which_echo() -> PathBuf {
        [
            system_paths::BIN_ECHO.to_string(),
            format!("{}/echo", system_paths::USR_BIN),
        ]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
        .unwrap()
    }

    #[test_id(tfqqqvq)]
    #[test]
    fn an_ensure_program_that_is_not_a_shell_script_is_run_as_itself() {
        let t = testkit::TempDir::new("landing-pass-ensure-direct");
        let p = t.path().join("echo");
        std::os::unix::fs::symlink(which_echo(), &p).unwrap();
        assert_eq!(tools().ensure(&p), vec![String::new()]);
    }

    #[test_id(thjh6qe)]
    #[test]
    fn an_ensure_program_that_is_missing_says_so() {
        let t = testkit::TempDir::new("landing-pass-ensure-missing");
        let out = tools().ensure(&t.path().join("target-reap"));
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("not an executable file"), "{out:?}");
    }

    #[test_id(tcgbqzc)]
    #[test]
    fn an_ensure_shell_script_without_a_shebang_is_still_run_by_bash() {
        let t = testkit::TempDir::new("landing-pass-ensure-sh");
        let p = t.path().join("unit-ensure.sh");
        testkit::write_exe(&p, "echo ensured\n");
        assert_eq!(tools().ensure(&p), vec!["ensured"]);
    }
}

#[cfg(test)]
mod arm_answer_tests {
    use super::arm_answer;

    #[test_id(tbdstmq)]
    #[test]
    fn an_unarmed_answer_carries_what_forge_printed_and_an_armed_one_nothing() {
        assert_eq!(arm_answer(0, b""), Ok(()));
        assert_eq!(arm_answer(3, "unprotected: main requires no status check — run forge branch-protect deck main <check>, naming a check its CI reports\n".as_bytes()), Err("unprotected: main requires no status check — run forge branch-protect deck main <check>, naming a check its CI reports".into()));
        assert_eq!(arm_answer(1, b""), Err(String::new()));
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test_id(tpp9ap3)]
    #[test]
    fn the_pass_reads_the_declared_text_only_paths() {
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let dir = testkit::TempDir::new("landing-pass-text-only");
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_QUEUE_TEXT_ONLY", "notes/ X.txt")],
        );
        let release = dir.path().join("release");
        fs::create_dir_all(release.join("bin")).unwrap();
        testkit::write_exe(release.join("bin/queue"), "#!/bin/sh\n");
        let _g = testkit::env(&[
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
            ("SPIRA_LC_BIN", release.join("bin/queue").to_str()),
        ]);
        let (s, _) = parse_context("run=/nonexistent\0", &home).unwrap();
        assert_eq!(s.text_only, ["notes/", "X.txt"]);
    }
}

#[cfg(test)]
mod image_check_answer_tests {
    use super::*;

    #[test_id(tcg1bn9)]
    #[test]
    fn the_image_check_answer_names_the_executor_that_lacks_the_image() {
        assert_eq!(parse_image_check("present\n"), ImageCheck::Present);
        assert_eq!(
            parse_image_check("absent f2656\n"),
            ImageCheck::Absent("f2656".into())
        );
        assert_eq!(
            parse_image_check("absent f2656 executor=adapter-x\n"),
            ImageCheck::ExecutorAbsent {
                tag: "f2656".into(),
                executor: "adapter-x".into()
            }
        );
        assert!(matches!(
            parse_image_check("absent  executor=adapter-x\n"),
            ImageCheck::Unreadable(_)
        ));
    }
}

#[cfg(test)]
mod escalation_tests {
    use super::*;
    use crate::ports::Lib;
    use spira_store::lc_call::{LcClient, Reply, Transport};
    use std::sync::Arc;

    struct Silent;

    impl Transport for Silent {
        fn exchange(
            &self,
            _argv: &[String],
            _stdin: Option<&str>,
            _d: std::time::Duration,
        ) -> Result<Reply, String> {
            Err("no store in this test".into())
        }
    }

    struct Box_ {
        _dir: testkit::TempDir,
        mail: PathBuf,
        toml: PathBuf,
        home: PathBuf,
    }

    fn mail_box(tag: &str) -> Box_ {
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let dir = testkit::TempDir::new(tag);
        let mail = dir.path().join("mail");
        let run = dir.path().join("run");
        let kinds = home.join("mail/kinds");
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[
                ("SPIRA_MAIL", mail.to_str().unwrap()),
                ("SPIRA_RUN", run.to_str().unwrap()),
                ("SPIRA_MAIL_KINDS", kinds.to_str().unwrap()),
                (
                    "SPIRA_MAIL_INDEX",
                    dir.path().join("index").to_str().unwrap(),
                ),
                ("SPIRA_DB", ""),
            ],
        );
        Box_ {
            _dir: dir,
            mail,
            toml,
            home,
        }
    }

    fn lib(dir: &Path) -> RealLib<'static> {
        let out: &'static Reporter = Box::leak(Box::new(crate::report::Reporter::stdout(None)));
        RealLib {
            seam: SeamRunner {
                home: dir.to_path_buf(),
                out,
            },
            s: Settings::for_run(dir.to_path_buf()),
            beads: RealBeads {
                home: PathBuf::from(system_paths::NONEXISTENT),
                timeout: 5,
                home_repo: "spira".into(),
                fixture: None,
                lc_bin: None,
                client: Some(LcClient::over(Arc::new(Silent), true)),
            },
            bus: spira_pub::report::Bus::Off,
        }
    }

    fn delivered(b: &Box_, mailbox: &str) -> Vec<String> {
        let dir = b.mail.join(mailbox);
        ["new", "cur"]
            .iter()
            .flat_map(|d| mail::maildir::sorted_entries(&dir.join(d)))
            .map(|f| std::fs::read_to_string(f).unwrap())
            .collect()
    }

    fn header(msg: &str, name: &str) -> String {
        mail::message::header_ci_before_blank(msg, name)
            .trim()
            .to_string()
    }

    fn escalations(l: &RealLib, b_repo: &Path) -> Vec<(String, String)> {
        let repo = "spira";
        let mut sent = Vec::new();
        let (s, d, _) = crate::ask::red_recurring_mail("sp-a", "spira/sp-a", repo, "unit", 3);
        l.ask_red_recurring("sp-a", "spira/sp-a", repo, "unit", "0");
        sent.push((s, d));
        let (s, d, _) = crate::ask::rebase_refused_mail("sp-b", "spira/sp-b", repo, "dirty");
        l.ask_rebase_refused("sp-b", "spira/sp-b", repo, "dirty");
        sent.push((s, d));
        let (s, _) = crate::ask::budget_deferred_mail("spira/sp-c", repo, 2);
        l.ask_budget_deferred("spira/sp-c", repo, 2);
        sent.push((s, String::new()));
        let gone = b_repo.join("gone");
        let (s, _) = crate::ask::repo_unreadable_mail(repo, &gone);
        l.ask_repo_unreadable(repo, &gone);
        sent.push((s, String::new()));
        let (s, d, _) = crate::ask::refresh_loop_mail(
            "sp-f",
            "spira/sp-f",
            repo,
            "local/main",
            "?",
            3,
            3,
            "(could not read sp-f — say so rather than pretend)",
        );
        l.ask_refresh_loop(b_repo, repo, "spira/sp-f", "sp-f", "local/main", 3);
        sent.push((s, d));
        let (s, d, _) =
            crate::ask::machinery_mail("sp-d", "spira/sp-d", repo, "NO_VERDICT", "r", 2, "ev");
        l.ask_machinery("sp-d", "spira/sp-d", repo, "NO_VERDICT", "r", 2, "ev")
            .unwrap();
        sent.push((s, d));
        let (s, d, _) =
            crate::ask::machinery_class_mail(repo, "r", "spira/sp-e", "NO_VERDICT", 2, "ev");
        l.ask_machinery_class(repo, "r", "spira/sp-e", "NO_VERDICT", 2, "ev")
            .unwrap();
        sent.push((s, d));
        sent
    }

    #[test_id(tqj4ghe)]
    #[test]
    fn every_escalation_reaches_the_concierge_and_none_goes_to_the_operator() {
        let b = mail_box("landing-pass-escalate-concierge");
        let _g = testkit::env(&[
            ("SPIRA_HOME", b.home.to_str()),
            ("SPIRA_TOML", b.toml.to_str()),
            ("SPIRA_MAIL_FROM", None),
            ("SPIRA_MAIL_LINT_CONSIDERED", None),
        ]);
        let l = lib(b._dir.path());
        let sent = spira_config::process::with_fresh(|| escalations(&l, b._dir.path())).unwrap();
        let got = delivered(&b, "concierge");
        for (subject, default) in &sent {
            let m = got
                .iter()
                .find(|m| header(m, "subject") == *subject)
                .unwrap_or_else(|| panic!("no message for {subject:?} in {got:?}"));
            assert_eq!(header(m, "x-spira-default"), *default, "{subject}");
            assert!(!m.contains("Routed here"), "{subject}");
            let kind = if default.is_empty() {
                "alert"
            } else {
                "question"
            };
            assert_eq!(header(m, "x-spira-kind"), kind, "{subject}");
        }
        assert_eq!((got.len(), sent.len()), (7, 7), "{got:?}");
        assert_eq!(delivered(&b, "operator"), Vec::<String>::new());
    }

    #[test_id(tnk0w5y)]
    #[test]
    fn a_standing_condition_is_mailed_to_the_concierge_once_across_passes() {
        let b = mail_box("landing-pass-escalate-once");
        let _g = testkit::env(&[
            ("SPIRA_HOME", b.home.to_str()),
            ("SPIRA_TOML", b.toml.to_str()),
            (
                "SPIRA_MAIL_REPEAT_CONSIDERED",
                Some("the pass is under test: only its own check may dedupe"),
            ),
            ("SPIRA_MAIL_FROM", None),
            ("SPIRA_MAIL_LINT_CONSIDERED", None),
        ]);
        let l = lib(b._dir.path());
        spira_config::process::with_fresh(|| {
            for _pass in 0..2 {
                escalations(&l, b._dir.path());
            }
        })
        .unwrap();
        let got = delivered(&b, "concierge");
        assert_eq!(got.len(), 7, "one per condition, not per pass: {got:?}");
    }
}
