//! queue.local's terminal step and its undo: land-local, rollback-local (DESIGN.md §2.2,
//! §8 D2/D12/D13).

use std::fs;
use std::path::{Path, PathBuf};

use super::{
    actor, czar_ok, idents, lock_held_by_caller, read_text, repo_path, require_lc, resolve,
    take_lock, World, FAIL, OK, USAGE,
};
use crate::cli::Text;
use crate::model::{LandMode, Member};
use crate::records::{self, write_atomic};

/// The round's own binaries: `<worktree>/target/release`, when that worktree is checked
/// out at `head`'s tree and holds at least one executable (testenv's SPIRA_ARTIFACTS
/// contract, testenv/DESIGN.md §5). Err is the refusal text.
pub fn round_bins(w: &World, repo: &Path, head: &str, worktree: &Path) -> Result<PathBuf, String> {
    let want = w.git.rev_parse(repo, &format!("{head}^{{tree}}"));
    let have = w.git.rev_parse(worktree, "HEAD^{tree}");
    if want.is_none() || want != have {
        return Err(format!(
            "the worktree at {} is not at {head}'s tree (HEAD^{{tree}}={}) — its target/release is not this round's build",
            worktree.display(),
            have.unwrap_or_else(|| "<none>".into())
        ));
    }
    let dir = worktree.join("target").join("release");
    let has_exe = fs::read_dir(&dir)
        .map(|rd| {
            rd.flatten()
                .any(|e| super::simple::is_executable(&e.path()))
        })
        .unwrap_or(false);
    if !has_exe {
        return Err(format!(
            "no built binaries for {head} at {} — run testenv --profile release in the round worktree first",
            dir.display()
        ));
    }
    Ok(dir)
}

/// The `bin/` of the release in force, lent to a text-only head: those binaries are the tested
/// build of the same non-text tree (law-text-only-changes-land-without-a-round). `Ok(None)` when
/// landing `repo` publishes no release; Err names the first condition that fails.
pub fn lent_bins(
    w: &World,
    s: &crate::ports::Settings,
    repo: &str,
    path: &Path,
    head: &str,
) -> Result<Option<PathBuf>, String> {
    if !ships_release(s, repo) {
        return Ok(None);
    }
    let Some(releases) = s.releases.as_deref() else {
        return Ok(None);
    };
    let rel = fs::read_link(releases.join("current"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .ok_or_else(|| "the release in force names no release".to_string())?;
    let commit = match source_commit(w, s, path, &rel) {
        Ok(c) => c,
        Err(Unbound::Missing) => {
            return Err(format!(
                "the release in force ({rel}) is not a commit of this repository"
            ))
        }
        Err(Unbound::Broken(why)) => return Err(why),
    };
    let label = if commit == rel {
        rel.clone()
    } else {
        format!("{rel}, bound to {commit}")
    };
    if !w.git.is_ancestor(path, &commit, head) {
        return Err(format!(
            "the release in force ({label}) is not an ancestor of {head}"
        ));
    }
    if !super::simple::diff_is_text_only(w, s, path, &commit, head) {
        return Err(format!(
            "{head}'s diff from the release in force ({label}) touches non-text paths"
        ));
    }
    let bin = releases.join(&rel).join("bin");
    if !super::simple::is_executable(&bin.join("release")) {
        return Err(format!(
            "the release in force ({rel}) has no executable {}",
            bin.join("release").display()
        ));
    }
    Ok(Some(bin))
}

/// Why a release stands for no commit of the harness repository.
pub enum Unbound {
    /// Its name is no commit here and nothing binds it to one.
    Missing,
    /// Its binding cannot be used; the text names it.
    Broken(String),
}

/// The commit of `path` that `rel` was made from: its own name when that is a commit here, else
/// the commit its binding names, while that commit's tree is still the one the binding recorded.
pub fn source_commit(
    w: &World,
    s: &crate::ports::Settings,
    path: &Path,
    rel: &str,
) -> Result<String, Unbound> {
    if w.git.rev_parse(path, rel).is_some() {
        return Ok(rel.to_string());
    }
    let state = release::deploy::state_dir(&s.run);
    let bound = match release::bind::read(&state, rel) {
        Ok(Some(b)) => b,
        Ok(None) => return Err(Unbound::Missing),
        Err(e) => {
            return Err(Unbound::Broken(format!(
                "the binding of release {rel}: {e}"
            )))
        }
    };
    let fix = format!(
        "`release bind update {rel}` checks it again, `release bind delete {rel}` removes it"
    );
    if w.git
        .rev_parse(path, &format!("{}^{{commit}}", bound.commit))
        .is_none()
    {
        return Err(Unbound::Broken(format!(
            "the binding of release {rel} names {}, which is not a commit of this repository; {fix}",
            bound.commit
        )));
    }
    let tree = w
        .git
        .rev_parse(path, &format!("{}^{{tree}}", bound.commit))
        .unwrap_or_default();
    if tree != bound.tree {
        return Err(Unbound::Broken(format!(
            "the binding of release {rel} records tree {} for {}, whose tree is now {tree}; {fix}",
            bound.tree, bound.commit
        )));
    }
    Ok(bound.commit)
}

/// The `bin/` of a release whose tree is `head`'s: the tested build of exactly that tree
/// (law-deploy-the-tested-artifacts). The release in force is tried first. `Ok(None)` when
/// landing `repo` publishes no release.
pub fn tree_bins(
    w: &World,
    s: &crate::ports::Settings,
    repo: &str,
    path: &Path,
    head: &str,
) -> Result<Option<PathBuf>, String> {
    if !ships_release(s, repo) {
        return Ok(None);
    }
    let Some(releases) = s.releases.as_deref() else {
        return Ok(None);
    };
    let Some(tree) = w.git.rev_parse(path, &format!("{head}^{{tree}}")) else {
        return Err(format!("cannot resolve {head}^{{tree}}"));
    };
    let current = fs::read_link(releases.join("current"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    let mut names: Vec<String> = fs::read_dir(releases)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n != "current")
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    if let Some(c) = current {
        names.retain(|n| *n != c);
        names.insert(0, c);
    }
    let mut unusable = Vec::new();
    for name in names {
        let bin = releases.join(&name).join("bin");
        let commit = match source_commit(w, s, path, &name) {
            Ok(c) => c,
            Err(Unbound::Missing) => continue,
            Err(Unbound::Broken(why)) => {
                unusable.push(why);
                continue;
            }
        };
        if w.git
            .rev_parse(path, &format!("{commit}^{{tree}}"))
            .as_deref()
            == Some(tree.as_str())
            && super::simple::is_executable(&bin.join("release"))
        {
            return Ok(Some(bin));
        }
    }
    let unusable = unusable
        .iter()
        .map(|why| format!(" ({why})"))
        .collect::<String>();
    Err(format!("no release has {head}'s tree {tree}{unusable}"))
}

/// Refuses, naming the key, a landing verb of the Home repository whose registry lacks `SPIRA_HOME_REPO_SHIPS_RELEASE`.
pub(super) fn refuses_unregistered_ships_key(w: &World, label: &str, c: &super::Ctx) -> bool {
    if c.r.name != c.s.home_repo || c.s.home_ships_release.is_some() {
        return false;
    }
    w.err(format!(
        "queue {label}: {} is not a registered config key — refusing, nothing changed",
        spira_config::process::HOME_REPO_SHIPS_RELEASE_KEY
    ));
    true
}

/// True when landing `repo` publishes a release: it is the Home repository, which ships the runtime, and a release is in force.
pub fn ships_release(s: &crate::ports::Settings, repo: &str) -> bool {
    repo == s.home_repo
        && s.home_ships_release == Some(true)
        && s.releases
            .as_deref()
            .is_some_and(super::deploy::release_in_force)
}

/// Where tree certificates are kept, as the gate resolves it.
pub fn verdicts_dir(w: &World, s: &crate::ports::Settings) -> PathBuf {
    gate::cert::verdicts_dir(w.var("SPIRA_VERDICTS").as_deref(), &s.run)
}

/// §8 D12: Ok when a round GREEN (the full corpus on a round VM) certifies exactly `head`'s
/// tree in `repo` (`gate::cert`, matched by (repo, tree) alone), naming it on stderr. A gate
/// PASS is a budgeted selection and never certifies a landing; Err is the refusal text.
pub fn certified(
    w: &World,
    path: &Path,
    repo: &str,
    s: &crate::ports::Settings,
    head: &str,
    _head_arg: &str,
) -> Result<(), String> {
    let Some(tree) = w.git.rev_parse(path, &format!("{head}^{{tree}}")) else {
        return Err(format!(
            "cannot resolve {head}^{{tree}} — nothing can say what would land"
        ));
    };
    let policy = round_policy(w, repo)?;
    let found = round_cert(w, repo, s, &tree);
    let lint_refused = policy.as_ref().is_some_and(|p| !p.text_lands_by_lint());
    if lint_refused
        && found
            .as_ref()
            .is_some_and(|c| c.source == gate::cert::Source::LintOnly)
    {
        return Err(format!(
            "{head}'s tree {tree} in {repo} carries only a lint-only certificate, and the check policy of {repo} sets text_lands_by_lint = false: cut a round with batcher, whose GREEN certifies it"
        ));
    }
    let certifies = |c: &gate::cert::Cert| match (&c.source, &policy) {
        (gate::cert::Source::LintOnly, _) | (gate::cert::Source::Round, None) => Ok(()),
        (gate::cert::Source::Round, Some(p)) => {
            gate::cert::round_evidence_gap(p, c).map_or(Ok(()), Err)
        }
        (gate::cert::Source::Gate, _) => Err(String::new()),
    };
    let gate_only = found
        .as_ref()
        .is_some_and(|c| c.source == gate::cert::Source::Gate);
    match found {
        Some(c) if certifies(&c).is_ok() => {
            w.err(format!(
                "queue land-local: tree {tree} certified by {} {} ({}, {} at {})",
                c.source.word(),
                c.source.verdict(),
                c.rev,
                c.branch,
                c.when
            ));
            Ok(())
        }
        Some(c) if !gate_only => Err(format!(
            "{head}'s tree {tree} in {repo} has a round GREEN, but not under the round checks in force: {}",
            certifies(&c).unwrap_err()
        )),
        _ => Err(format!(
            "no round GREEN for {head}'s tree {tree} in {repo} — {}nothing ran the full suite on it; cut a round with batcher (a gate PASS is a budgeted selection and does not certify a landing), or SPIRA_LAND_UNGATED=<reason> with SPIRA_LAND_UNGATED_BY=<concierge|operator> and SPIRA_LAND_UNGATED_EVIDENCE=<rev on the tip> to land it ungated, logged",
            if gate_only { "only a budgeted gate PASS exists, and " } else { "" }
        )),
    }
}

/// The certificate recorded for `tree` in `repo`, whatever its source.
pub fn round_cert(
    w: &World,
    repo: &str,
    s: &crate::ports::Settings,
    tree: &str,
) -> Option<gate::cert::Cert> {
    gate::cert::path(&verdicts_dir(w, s), repo, tree)
        .and_then(|p| w.env.read_file(&p).ok())
        .and_then(|text| gate::cert::certifies(&text, repo, tree))
}

/// The registered policy whose round checks govern `repo`'s rounds, or `None` when none does;
/// `Err` when it cannot be read, never an absent one.
pub fn round_policy(
    w: &World,
    repo: &str,
) -> Result<Option<spira_config::check_policy::CheckPolicy>, String> {
    match w.lib.toml_path() {
        None => Ok(None),
        Some(toml) => w
            .config
            .check_policy(&toml, repo)
            .map(|p| p.filter(|p| p.governs_rounds()))
            .map_err(|e| format!("the registered check policy of {repo} cannot be read: {e}")),
    }
}

/// Whether `repo` may land a change by lint. A policy that cannot be read says no, so the change
/// goes to the gate, which refuses on it.
pub fn text_lands_by_lint(w: &World, repo: &str) -> bool {
    round_policy(w, repo).is_ok_and(|p| p.is_none_or(|p| p.text_lands_by_lint()))
}

/// An ungated landing's provenance: who broke the glass, why, and the commit in the head's
/// own history that records the lost evidence.
pub struct BreakGlass {
    pub reason: String,
    pub by: String,
    pub evidence: String,
}

/// An ungated landing's provenance handed in by a verb that carries it, instead of the
/// environment `land-local` reads it from.
pub struct UngatedOverride {
    pub reason: String,
    pub by: String,
    pub evidence: String,
    /// `<id>:<tip>` when the head only undoes that landing and delivers no member.
    pub reverts: Option<String>,
}

/// Whether an ungated landing of `head` would be admitted, without landing anything.
pub fn ungated_admitted(
    w: &World,
    repo: &Path,
    head: &str,
    o: &UngatedOverride,
) -> Result<(), String> {
    break_glass(w, repo, head, o.reason.clone(), Some(o)).map(|_| ())
}

fn break_glass(
    w: &World,
    repo: &Path,
    head: &str,
    reason: String,
    given: Option<&UngatedOverride>,
) -> Result<BreakGlass, String> {
    let by = given.map_or_else(
        || w.var("SPIRA_LAND_UNGATED_BY").unwrap_or_default(),
        |o| o.by.clone(),
    );
    let reverting = given.is_some_and(|o| o.reverts.is_some());
    if by != "concierge" && by != "operator" && !(reverting && by == "batcher") {
        return Err(format!(
            "SPIRA_LAND_UNGATED_BY must be concierge or operator (got {by:?})"
        ));
    }
    let spec = given.map_or_else(
        || w.var("SPIRA_LAND_UNGATED_EVIDENCE").unwrap_or_default(),
        |o| o.evidence.clone(),
    );
    if spec.is_empty() {
        return Err("SPIRA_LAND_UNGATED_EVIDENCE=<rev in the head's history> is required".into());
    }
    crate::ident::check("evidence", &spec)?;
    let Some(evidence) = w.git.rev_parse(repo, &spec) else {
        return Err(format!("evidence {spec} does not resolve"));
    };
    if !w.git.is_ancestor(repo, &evidence, head) {
        return Err(format!("evidence {evidence} is not on the tip {head}"));
    }
    Ok(BreakGlass {
        reason,
        by,
        evidence,
    })
}

/// Members from `--members`: `id:tip` tokens, comma or space separated; a token with no
/// tip (or an empty one) landed at the head.
pub fn land_members(text: &str, head: &str) -> Vec<Member> {
    crate::model::parse_members(text)
        .into_iter()
        .map(|m| {
            if m.tip.is_empty() {
                Member {
                    id: m.id,
                    tip: head.to_string(),
                }
            } else {
                m
            }
        })
        .collect()
}

pub fn land_local(
    w: &World,
    repo: Option<&str>,
    head_arg: &str,
    members: &Text,
    worktree: Option<&Path>,
) -> i32 {
    land_local_with(w, repo, head_arg, members, worktree, lock_held_by_caller(w))
}

/// [`land_local`] for a caller that already holds the repository's queue lock.
pub fn land_local_with(
    w: &World,
    repo: Option<&str>,
    head_arg: &str,
    members: &Text,
    worktree: Option<&Path>,
    lock_held: bool,
) -> i32 {
    land_local_deferring(w, repo, head_arg, members, worktree, lock_held, false, None).0
}

/// A release verified and ready to activate, held back by a landing that has later steps.
pub struct PendingActivation {
    plan: super::deploy::Plan,
    sha: String,
    head: String,
    base: String,
    marker: PathBuf,
    pin: Option<PathBuf>,
    /// The queue directory and repository the activation lock is taken under.
    queue_dir: PathBuf,
    repo: String,
    /// The landing mail, held until the activation's outcome can be told in it.
    mail: Option<LandingMail>,
}

struct LandingMail {
    mailbox: String,
    repo: String,
    subject: String,
    body: String,
    ungated: bool,
    run: PathBuf,
    record: String,
}

/// How long a landing waits on an activation that is not under its activation lock.
const BUSY_WAIT_SECS: u64 = 3600;
const BUSY_POLL_SECS: u64 = 10;

/// `activate-landed`: activate the landing ref's release when `current` is behind it. Every
/// activation ends with it, after its caller's own records, since it restarts services again; a
/// detached one runs it too, since the landing that waited may have been restarted away.
pub fn activate_landed(w: &World, repo: Option<&str>) -> i32 {
    if !czar_ok(w) {
        return FAIL;
    }
    let Ok(c) = resolve(w, "activate-landed", repo) else {
        return FAIL;
    };
    let Ok(path) = repo_path(w, "activate-landed", &c) else {
        return FAIL;
    };
    let releases =
        c.s.releases
            .clone()
            .filter(|r| super::deploy::release_in_force(r));
    let (Some(base), Some(releases)) = (c.r.landref.clone(), releases) else {
        return OK;
    };
    if c.r.name != c.s.home_repo || c.s.home_ships_release == Some(false) {
        return OK;
    }
    let crate::lock::Acquire::Held(_serial) =
        crate::lock::try_activation_lock(&c.s.queue_dir, &c.r.name)
    else {
        w.out("queue activate-landed: the activation lock is held; leaving it to the holder");
        return OK;
    };
    let marker = c.queue_file("deploy-fault");
    PendingActivation {
        plan: super::deploy::Plan {
            repo: path,
            landref: base.clone(),
            releases,
            run: c.s.run.clone(),
            bins: None,
            db: c.s.db.clone(),
            fault_marker: Some(marker.clone()),
        },
        sha: String::new(),
        head: String::new(),
        base,
        marker,
        pin: None,
        queue_dir: c.s.queue_dir.clone(),
        repo: c.r.name.clone(),
        mail: None,
    }
    .activate_newer(w);
    OK
}

/// The sentence a landing mail closes with about its release; empty when no activation was tried.
fn deploy_note(head: &str, outcome: Option<&super::deploy::Outcome>) -> String {
    match outcome {
        Some(super::deploy::Outcome::Activated(sha)) => format!(" Release {sha} activated."),
        Some(super::deploy::Outcome::Superseded(why)) => format!(" Release not activated: {why}."),
        Some(super::deploy::Outcome::Fault(why)) => {
            format!(" DEPLOY FAULT: {head} landed but its release was not activated: {why}.")
        }
        None => String::new(),
    }
}

fn release_note(outcome: Option<&super::deploy::Outcome>) -> String {
    match outcome {
        Some(super::deploy::Outcome::Activated(sha)) => sha.clone(),
        Some(super::deploy::Outcome::Superseded(why)) => format!("not activated: {why}"),
        _ => "none".into(),
    }
}

/// A gated landing whose release did not fault is a record; only an ungated or faulted one is an alert.
fn send_landing_mail(
    w: &World,
    m: LandingMail,
    head: &str,
    outcome: Option<&super::deploy::Outcome>,
) {
    let faulted = matches!(outcome, Some(super::deploy::Outcome::Fault(_)));
    if !m.ungated && !faulted {
        super::landing_log(
            &m.run,
            &format!("{} release={}", m.record, release_note(outcome)),
        );
        return;
    }
    w.lib.notify(
        &m.mailbox,
        &m.repo,
        &m.subject,
        &format!("{}{}", m.body, deploy_note(head, outcome)),
    );
}

impl PendingActivation {
    /// The plan that re-activates an existing release, for the undo of this one.
    pub fn rollback_plan(&self) -> super::deploy::Plan {
        super::deploy::Plan {
            bins: None,
            fault_marker: None,
            ..self.plan.clone()
        }
    }

    /// Give the release up unactivated, releasing its pin.
    pub fn discard(mut self, w: &World) {
        if let Some(m) = self.mail.take() {
            send_landing_mail(w, m, &self.head, None);
        }
        if let Some(pin) = &self.pin {
            let _ = fs::remove_file(pin);
        }
    }

    /// Switch the running system onto the release. A landing's last step: the new release may
    /// retire keys the running release's tools require, so nothing after it can rely on them.
    ///
    /// Runs with the queue lock RELEASED (over-broad-scopes #3, sp-ipwlic): the landing is
    /// recorded, and an activation restarts services and drains oneshots for minutes, so a claim
    /// or a round verb held behind it timed out and failed. Activations serialise on their own
    /// lock instead, and one whose head a later landing has already moved past is not run: that
    /// landing's release carries this one, and activating this one after it would roll back.
    pub fn activate(mut self, w: &World) -> super::deploy::Outcome {
        let outcome = self.run_activation(w);
        if let Some(m) = self.mail.take() {
            send_landing_mail(w, m, &self.head, Some(&outcome));
        }
        outcome
    }

    fn run_activation(&self, w: &World) -> super::deploy::Outcome {
        let _serial = crate::lock::activation_lock(&self.queue_dir, &self.repo);
        let outcome = self.activate_locked(w);
        if let Some(pin) = &self.pin {
            let _ = fs::remove_file(pin);
        }
        outcome
    }

    /// The landing ref may have moved while the activation lock was held, by a landing whose own
    /// process did not survive the restarts: activate its release until `current` is at the tip.
    /// The caller holds the activation lock.
    fn activate_newer(&self, w: &World) {
        loop {
            let Some(tip) = w.git.rev_parse(&self.plan.repo, &self.base) else {
                return;
            };
            let current = super::deploy::current_name(&self.plan.releases);
            let built = self.plan.releases.join(&tip).join("bin").join("release");
            if current == tip
                || !super::simple::is_executable(&built)
                || !w.git.is_ancestor(&self.plan.repo, &current, &tip)
                || self.failed(&tip).is_some()
            {
                return;
            }
            w.out(format!(
                "queue land-local: {} is at {tip}, ahead of the release in force ({current}); activating it next",
                self.base
            ));
            let next = PendingActivation {
                plan: self.plan.clone(),
                sha: tip.clone(),
                head: tip,
                base: self.base.clone(),
                marker: self.marker.clone(),
                pin: None,
                queue_dir: self.queue_dir.clone(),
                repo: self.repo.clone(),
                mail: None,
            };
            if !matches!(
                next.activate_locked(w),
                super::deploy::Outcome::Activated(_)
            ) {
                return;
            }
        }
    }

    /// Why `head`'s activation already failed, from the deploy-fault marker.
    fn failed(&self, head: &str) -> Option<String> {
        let marker = fs::read_to_string(&self.marker).ok()?;
        let (marked, why) = marker.trim_end().split_once(' ')?;
        (marked == head).then(|| why.to_string())
    }

    fn activate_locked(&self, w: &World) -> super::deploy::Outcome {
        let deadline = w.clock.now() + BUSY_WAIT_SECS;
        let outcome = loop {
            if let Some(why) = self.failed(&self.head) {
                w.err(format!(
                    "queue land-local: release {} not activated: its activation already failed",
                    self.sha
                ));
                return super::deploy::Outcome::Fault(why);
            }
            if super::deploy::current_name(&self.plan.releases) == self.sha {
                w.out(format!(
                    "queue land-local: release {} is already in force",
                    self.sha
                ));
                return super::deploy::Outcome::Activated(self.sha.clone());
            }
            if let Some(tip) = w.git.rev_parse(&self.plan.repo, &self.base) {
                if tip != self.head {
                    let why = if w.git.is_ancestor(&self.plan.repo, &self.head, &tip) {
                        format!(
                            "{} already moved past {} to {tip}; that landing's release carries this one",
                            self.base, self.head
                        )
                    } else {
                        format!("{} was moved back off {} to {tip}", self.base, self.head)
                    };
                    w.out(format!(
                        "queue land-local: release {} not activated: {why}",
                        self.sha
                    ));
                    return super::deploy::Outcome::Superseded(why);
                }
            }
            match super::deploy::activate(w, &self.plan, &self.sha) {
                Ok(()) => break super::deploy::Outcome::Activated(self.sha.clone()),
                Err(why) if super::deploy::busy(&why) && w.clock.now() < deadline => {
                    w.out(format!(
                        "queue land-local: another activation is running; release {} waits for it to end",
                        self.sha
                    ));
                    w.clock.sleep(BUSY_POLL_SECS);
                }
                Err(why) => break super::deploy::Outcome::Fault(why),
            }
        };
        match &outcome {
            super::deploy::Outcome::Activated(sha) => {
                let _ = fs::remove_file(&self.marker);
                w.out(format!("queue land-local: activated release {sha}"));
            }
            super::deploy::Outcome::Superseded(_) => {}
            super::deploy::Outcome::Fault(why) => {
                w.err(format!(
                    "LAND DEPLOY FAILED for {}: {why} — current is untouched (still {}); {} is at {} and the landing stays recorded",
                    self.head,
                    super::deploy::current_name(&self.plan.releases),
                    self.base,
                    self.head
                ));
                let _ = write_atomic(&self.marker, &format!("{} {why}\n", self.head));
            }
        }
        outcome
    }
}

/// `land_local_with`, returning the activation instead of running it when `defer` is set.
#[allow(clippy::too_many_arguments)]
pub fn land_local_deferring(
    w: &World,
    repo: Option<&str>,
    head_arg: &str,
    members: &Text,
    worktree: Option<&Path>,
    lock_held: bool,
    defer: bool,
    given: Option<&UngatedOverride>,
) -> (i32, Option<PendingActivation>) {
    let rc = |r: i32| (r, None);
    if !czar_ok(w) {
        return rc(FAIL);
    }
    let reverts = given.and_then(|o| o.reverts.clone());
    let members_text = match read_text(w, members) {
        Ok(t) => t,
        Err(e) => {
            w.err(format!("queue land-local: cannot read the members: {e}"));
            return rc(USAGE);
        }
    };
    if reverts.is_none() && members_text.trim().is_empty() {
        w.err("queue land-local: --members is required");
        return rc(USAGE);
    }
    let Ok(c) = resolve(w, "land-local", repo) else {
        return rc(FAIL);
    };
    let Ok(path) = repo_path(w, "land-local", &c) else {
        return rc(FAIL);
    };
    let name = c.r.name.clone();
    if refuses_unregistered_ships_key(w, "land-local", &c) {
        return rc(FAIL);
    }
    if c.r.mode != LandMode::QueueLocal {
        w.err(format!(
            "queue land-local: repo is not in queue.local mode (mode={})",
            c.r.mode.as_str()
        ));
        return rc(FAIL);
    }
    let Some(base) = c.r.landref.clone() else {
        w.err(format!(
            "queue land-local: cannot resolve landing ref for {name}"
        ));
        return rc(FAIL);
    };
    // queue.local's base is a LOCAL branch that happens to contain a slash (local/main).
    if c.r.ref_remote(&base).is_some() {
        w.err(format!("queue land-local: {name} resolves to a remote-tracking ref ({base}) — not a queue.local base"));
        return rc(FAIL);
    }
    if idents(w, "land-local", &[("head", head_arg), ("base", &base)]).is_err() {
        return rc(FAIL);
    }
    let Some(head) = w.git.rev_parse(&path, head_arg) else {
        w.err("queue land-local: cannot resolve head");
        return rc(FAIL);
    };
    if let Some(wt) = worktree {
        if let Err(e) = crate::ident::check_path("worktree", &wt.display().to_string()) {
            w.err(format!("queue land-local: {e} — refused"));
            return rc(FAIL);
        }
    }
    let ms = if reverts.is_some() {
        Vec::new()
    } else {
        land_members(&members_text, &head)
    };
    for m in &ms {
        if idents(
            w,
            "land-local",
            &[("member id", &m.id), ("member tip", &m.tip)],
        )
        .is_err()
        {
            return rc(FAIL);
        }
    }
    let g = if lock_held {
        None
    } else {
        match take_lock(w, "land-local", &c, "") {
            Ok(g) => g,
            Err(r) => return rc(r),
        }
    };
    if require_lc(w, "land-local").is_err() {
        return rc(FAIL);
    }
    let Some(base_sha) = w.git.rev_parse(&path, &base) else {
        w.err(format!("queue land-local: cannot resolve {base}"));
        return rc(FAIL);
    };

    // Row 4: alarm (never refuse) on a foreign forge divergence, against the CACHED
    // remote-tracking ref — no fetch on the round's critical path.
    if let Some((remote, branch)) = &c.r.publish {
        if let Some(fsha) = w
            .git
            .rev_parse(&path, &format!("refs/remotes/{remote}/{branch}"))
        {
            let _ = w
                .lib
                .divergence(&c.s.mailbox, &c.s.queue_dir, &name, &path, &fsha, &base_sha);
        }
    }

    if !w.git.is_ancestor(&path, &base_sha, &head) {
        w.err(format!("queue land-local: {head} does not fast-forward from {base} ({base_sha}) — refused, nothing changed"));
        return rc(FAIL);
    }

    // Only a certified tree lands (§8 D12): a round GREEN for exactly this
    // head's tree, or the named, logged override.
    let ungated = match certified(w, &path, &name, &c.s, &head, head_arg) {
        Ok(()) => None,
        Err(refusal) => match given
            .map(|o| o.reason.clone())
            .or_else(|| w.var("SPIRA_LAND_UNGATED"))
            .map(|r| crate::ident::bounded_text(&r))
            .filter(|r| !r.is_empty())
        {
            Some(reason) => match break_glass(w, &path, &head, reason, given) {
                Ok(bg) => Some(bg),
                Err(why) => {
                    w.err(format!("queue land-local: {refusal}; SPIRA_LAND_UNGATED is set but {why}; refused, nothing changed"));
                    return rc(FAIL);
                }
            },
            None => {
                w.err(format!(
                    "queue land-local: {refusal}; refused, nothing changed"
                ));
                return rc(FAIL);
            }
        },
    };

    // A landing of the harness repository publishes a release (§8 D13); every precondition
    // is checked here, before the CAS. What ships is the round's own tested build (§8 D2).
    let pin = worktree.map(|wt| wt.join("target").join("release").join(gate::target::PIN));
    let bins = match worktree {
        Some(wt) if name != c.s.home_repo || c.s.home_ships_release == Some(true) => {
            match round_bins(w, &path, &head, wt) {
                Ok(b) => Some(b),
                Err(why) => {
                    w.err(format!("queue land-local: {why}; refused, nothing changed"));
                    return rc(FAIL);
                }
            }
        }
        _ => None,
    };
    // Only a landing of the harness (the repository releases are made from), and only
    // while a release is in force: before the cutover nothing runs one, and the first
    // activation is the cutover's, never a routine landing's.
    let in_force =
        c.s.releases
            .clone()
            .filter(|r| super::deploy::release_in_force(r));
    let plan = if name != c.s.home_repo || c.s.home_ships_release == Some(false) {
        None
    } else if let Some(releases) = in_force {
        match deploy_plan(w, &c.s, &path, &base, &head, releases, bins) {
            Ok(p) => Some(p),
            Err(why) => {
                w.err(format!("queue land-local: {why}; refused, nothing changed"));
                return rc(FAIL);
            }
        }
    } else {
        w.err(format!(
            "queue land-local: release step skipped: no release is in force ({}/current is absent) — production does not run {head} until a release is activated",
            c.s.releases.as_deref().map(|p| p.display().to_string()).unwrap_or_else(|| "<SPIRA_RELEASES unset>".into())
        ));
        None
    };

    // The release is built and verified before the ref moves: a release that cannot verify
    // never lands, so "landed" does not outrun "in force".
    let verified = match &plan {
        Some(p) => match super::deploy::build_and_verify(w, p, &head) {
            Ok(sha) => Some(sha),
            Err(why) => {
                // A head that will be landed again keeps its tested build pinned.
                let exit = match why {
                    super::deploy::Unbuilt::Tree(_) => {
                        if let Some(pin) = &pin {
                            let _ = fs::remove_file(pin);
                        }
                        super::LAND_RELEASE_REFUSED
                    }
                    super::deploy::Unbuilt::Host(_) => super::LAND_RELEASE_UNANSWERED,
                };
                w.err(format!("queue land-local: release {head} failed to build or verify: {why}; refused, {base} left at {base_sha}"));
                return rc(exit);
            }
        },
        None => None,
    };

    // A CAS, never a plain write.
    let base_ref = format!("refs/heads/{base}");
    if !super::move_ref(w, &name, &path, &base_ref, &head, Some(&base_sha)) {
        w.err(format!(
            "queue land-local: {base} moved concurrently — refused, nothing changed"
        ));
        return rc(FAIL);
    }
    if let Some(BreakGlass {
        reason,
        by,
        evidence,
    }) = &ungated
    {
        let tree = w
            .git
            .rev_parse(&path, &format!("{head}^{{tree}}"))
            .unwrap_or_else(|| "-".into());
        w.err(format!(
            "queue land-local: UNGATED LANDING of {head} (tree {tree}) onto {base} — no gate PASS or round GREEN certified it; SPIRA_LAND_UNGATED={reason} by={by} evidence={evidence}"
        ));
        super::landing_log(&c.s.run, &format!("QUEUE UNGATED {} repo={name} head={head} tree={tree} by={by} evidence={evidence} reason={reason}", w.clock.now()));
    }

    let seqfile = c.queue_file("round-seq");
    let n = records::read_seq(&seqfile) + 1;
    let archive = format!("refs/archive/rounds/{n}");
    let _ = super::move_ref(w, &name, &path, &archive, &head, None);
    let _ = write_atomic(&seqfile, &format!("{n}\n"));

    for m in &ms {
        record_land(w, &c.s.run, &name, m);
        w.lib.gh_issue_closeout(&m.id, &head, &path);
        super::helpers::close_on_land(w, &c.s.submitted_label, &m.id, &head);
        w.out(format!("queue land-local: {} landed at {head}", m.id));
    }
    let landed_ids: Vec<String> = ms.iter().map(|m| m.id.clone()).collect();
    match if landed_ids.is_empty() {
        Ok(Vec::new())
    } else {
        w.scripts.clear_landed(&landed_ids)
    } {
        Ok(ids) if ids.is_empty() => {}
        Ok(ids) => w.out(format!(
            "queue land-local: landing cleared registry row(s) {}",
            ids.join(" ")
        )),
        Err(e) => w.err(format!(
            "queue land-local: landed but registry rows were not cleared: {e}"
        )),
    }
    let lc_faults = ms
        .iter()
        .filter(|m| !lc_deliver(w, &path, &head, m, ungated.as_ref()))
        .count();
    for m in &ms {
        for why in super::integrate::land_carried(w, &c, &m.id, &head) {
            w.err(format!(
                "queue land-local: integration {}: member not landed: {why}",
                m.id
            ));
        }
    }
    // The landing is recorded; now publish its release (§8 D13). A fault never reverts the
    // ref or the records: it leaves `current` where it was and makes the exit non-zero.
    let pending = plan
        .as_ref()
        .zip(verified.as_deref())
        .map(|(p, sha)| PendingActivation {
            plan: super::deploy::Plan {
                fault_marker: Some(c.queue_file("deploy-fault")),
                ..p.clone()
            },
            sha: sha.to_string(),
            head: head.clone(),
            base: base.clone(),
            marker: c.queue_file("deploy-fault"),
            pin: pin.clone(),
            queue_dir: c.s.queue_dir.clone(),
            repo: c.r.name.clone(),
            mail: None,
        });
    let (mut pending, outcome) = if defer {
        (pending, None)
    } else {
        // The landing is recorded: the queue lock goes before the activation, not after it.
        drop(g);
        (None, pending.map(|p| p.activate(w)))
    };
    if pending.is_none() {
        if let Some(pin) = &pin {
            let _ = fs::remove_file(pin);
        }
    }
    let listed = if ms.is_empty() {
        "-".to_string()
    } else {
        ms.iter().map(Member::render).collect::<Vec<_>>().join(",")
    };
    let reverts_field = reverts
        .as_ref()
        .map(|r| format!(" reverts={r}"))
        .unwrap_or_default();
    let mail = LandingMail {
        mailbox: c.s.mailbox.clone(),
        repo: name.clone(),
        subject: format!("local landing (round {n})"),
        body: format!(
            "{base} fast-forwarded to {head} (round {n}, archived at {archive}). Members: {listed}{reverts_field}{}",
            ungated.as_ref().map(|r| format!(". UNGATED — no gate PASS or round GREEN for this tree; SPIRA_LAND_UNGATED={} by={} evidence={}", r.reason, r.by, r.evidence)).unwrap_or_default()
        ),
        ungated: ungated.is_some(),
        run: c.s.run.clone(),
        record: format!("QUEUE LANDED {} repo={name} round={n} base={base} head={head} members={listed}{reverts_field}", w.clock.now()),
    };
    match pending.as_mut() {
        Some(p) => p.mail = Some(mail),
        None => send_landing_mail(w, mail, &head, outcome.as_ref()),
    }
    w.out(format!(
        "queue land-local: {base} fast-forwarded to {head} (round {n}, archived at {archive})"
    ));
    if name == c.s.home_repo {
        sync_boundary_from_landed_tree(
            w,
            c.s.home_ships_release == Some(false),
            &c.s.run,
            &path,
            &head,
            worktree,
        );
        let log = c.s.run.join("gate-prebuild.log");
        if let Err(why) = w.scripts.prebuild_start(&name, &head, &log) {
            w.err(format!("queue land-local: could not start the build of {head} for the next gates ({why}); run `gate prebuild {name}`"));
        }
    }
    if !w.scripts.rebase_waiting_start(&name) {
        w.err(format!("queue land-local: could not start the rebase of the waiting beads; run `queue rebase-waiting {name}`"));
    }
    if outcome.is_some() {
        activate_landed(w, Some(&name));
    }
    if matches!(outcome, Some(super::deploy::Outcome::Fault(_))) {
        return (super::DEPLOY_FAULT, None);
    }
    if lc_faults > 0 {
        return (FAIL, pending);
    }
    (OK, pending)
}

/// Runs the boundary sync from a tree at the landed head: the handed worktree when it is at that
/// tree, else a scratch worktree. The registered path's working tree is never read.
fn sync_boundary_from_landed_tree(
    w: &World,
    skip_if_absent: bool,
    run: &Path,
    repo: &Path,
    head: &str,
    worktree: Option<&Path>,
) {
    let fail = |why: String| {
        w.err(format!(
            "queue land-local: boundary.sh sync failed ({why}); run `spira/boundary.sh sync`"
        ));
    };
    let landed_tree = w.git.rev_parse(repo, &format!("{head}^{{tree}}"));
    if let Some(wt) = worktree {
        if landed_tree.is_some() && w.git.rev_parse(wt, "HEAD^{tree}") == landed_tree {
            return sync_in(w, wt, skip_if_absent, fail);
        }
    }
    let wt = run
        .join("worktree")
        .join(format!(".boundary-sync-{}", w.env.pid()));
    w.git.worktree_prune(repo);
    w.git.worktree_remove(repo, &wt);
    if let Some(p) = wt.parent() {
        let _ = fs::create_dir_all(p);
    }
    if !w.git.worktree_add_detached(repo, &wt, head) {
        return fail(format!(
            "cannot check out {head} to read its spira/boundary.sh"
        ));
    }
    sync_in(w, &wt, skip_if_absent, fail);
    w.git.worktree_remove(repo, &wt);
}

fn sync_in(w: &World, tree: &Path, skip_if_absent: bool, fail: impl Fn(String)) {
    if skip_if_absent && !w.scripts.has_boundary_script(tree) {
        return;
    }
    let r = w.scripts.boundary_sync(tree);
    if r.rc != 0 {
        fail(format!("rc={}: {}", r.rc, r.err.trim()));
    }
}

/// The member's `land` record: its tip, and the commit its `reverts:` label names. The record is
/// goodput's only source of a revert, so a failed write is said, never silent.
fn record_land(w: &World, run: &Path, repo: &str, m: &Member) {
    if m.tip.is_empty() {
        return;
    }
    let reverts =
        w.bd.show(std::slice::from_ref(&m.id))
            .ok()
            .and_then(|rows| rows.into_iter().find(|r| r.id == m.id))
            .and_then(|r| {
                r.labels
                    .iter()
                    .find_map(|l| l.strip_prefix("reverts:").map(str::to_string))
            });
    let rec = tsd::land::LandRecord {
        repo: repo.into(),
        bead: m.id.clone(),
        commit: m.tip.clone(),
        reverts,
    };
    if let Err(e) = rec.write(run, &tsd::default_host(), &tsd::iso_utc(w.clock.now())) {
        w.err(format!(
            "queue land-local: {}: the landing is not recorded for goodput: {e}",
            m.id
        ));
    }
}

/// Settles a SUBMITTED or CERTIFIED row to LANDED when, and only when, its recorded tip is an
/// ancestor of `base` (and equals `evidence_tip`, when one is given). Returns the tip settled.
pub fn settle_landed_row(
    w: &World,
    path: &Path,
    base: &str,
    id: &str,
    evidence_tip: Option<&str>,
    by: &str,
) -> Result<String, String> {
    let row = w.lc.bead_row(id).ok_or("no lifecycle row")?;
    if !matches!(row.state.as_str(), "SUBMITTED" | "CERTIFIED") {
        return Err(format!("is {}, not SUBMITTED or CERTIFIED", row.state));
    }
    let tip = row
        .tip
        .filter(|t| !t.is_empty())
        .ok_or("has no recorded tip")?;
    if let Some(given) = evidence_tip.filter(|g| *g != tip) {
        return Err(format!(
            "--evidence-tip {given} is not its recorded tip {tip}"
        ));
    }
    let base_sha = w
        .git
        .rev_parse(path, base)
        .ok_or_else(|| format!("cannot resolve {base}"))?;
    if !w.git.is_ancestor(path, &tip, &base_sha) {
        return Err(format!(
            "its tip {tip} is not an ancestor of {base} ({base_sha})"
        ));
    }
    let (state, version) = w.lc.bead_state(id).ok_or("no lifecycle row")?;
    let proof = format!("settle-landed:{tip} ancestor-of:{base}@{base_sha}");
    let kind = serde_json::json!({"ContentOnBase": {"proof": proof}}).to_string();
    w.lc.bead_event(id, &state, version.trim(), by, &kind)
        .map_err(|(rc, e)| format!("spira-lc refused (rc={rc}): {e}"))?;
    Ok(tip)
}

/// A landed member's walk on spira-lc: Deliver (CERTIFIED -> IN_DELIVERY) then Delivered
/// (-> LANDED), from the row's own state and version. The landing is already recorded, so a
/// refusal is reported, never undone; false when the member did not reach LANDED.
pub fn lc_deliver(
    w: &World,
    path: &Path,
    head: &str,
    m: &Member,
    ungated: Option<&BreakGlass>,
) -> bool {
    let fail = |why: String| {
        w.err(format!(
            "queue land-local: spira-lc: {}: {why} — landed on the ref but not LANDED on spira-lc",
            m.id
        ));
        false
    };
    if !w.git.is_ancestor(path, &m.tip, head) {
        return fail(format!("tip {} is not an ancestor of {head}", m.tip));
    }
    let Some((mut state, version)) = w.lc.bead_state(&m.id) else {
        return fail("no lifecycle row".into());
    };
    let Ok(mut v) = version.trim().parse::<u64>() else {
        return fail(format!("unreadable version {version:?}"));
    };
    if state == "LANDED" {
        return true;
    }
    if let Some(g) = ungated.filter(|_| !matches!(state.as_str(), "CERTIFIED" | "IN_DELIVERY")) {
        let proof = format!("ungated:{}:{}:evidence={}", g.by, g.reason, g.evidence);
        let kind = serde_json::json!({"ContentOnBase": {"proof": proof}}).to_string();
        return match w.lc.bead_event(&m.id, &state, &v.to_string(), &g.by, &kind) {
            Ok(()) => true,
            Err((rc, e)) => fail(format!("LANDED refused from {state} (rc={rc}): {e}")),
        };
    }
    let who = actor(w);
    if state == "CERTIFIED" || state == "SUBMITTED" {
        if let Err((rc, e)) =
            w.lc.bead_event(&m.id, &state, &v.to_string(), &who, "\"Deliver\"")
        {
            return fail(format!("Deliver refused (rc={rc}): {e}"));
        }
        state = "IN_DELIVERY".into();
        v += 1;
    }
    if state != "IN_DELIVERY" {
        return fail(format!(
            "in state {state}, not SUBMITTED, CERTIFIED or IN_DELIVERY"
        ));
    }
    let kind = format!(
        "{{\"Delivered\":{{\"merge_sha\":\"{}\",\"proof\":\"ancestry\"}}}}",
        m.tip
    );
    match w.lc.bead_event(&m.id, &state, &v.to_string(), &who, &kind) {
        Ok(()) => true,
        Err((rc, e)) => fail(format!("Delivered refused (rc={rc}): {e}")),
    }
}

/// §8 D13's precondition for a landing of the harness while a release is in force: the
/// round's tested build to publish (law-deploy-the-tested-artifacts — never a rebuild). Err
/// is the refusal reason.
fn deploy_plan(
    w: &World,
    s: &crate::ports::Settings,
    repo: &Path,
    landref: &str,
    head: &str,
    releases: PathBuf,
    bins: Option<PathBuf>,
) -> Result<super::deploy::Plan, String> {
    let bins = match bins {
        Some(b) => b,
        None => {
            let tree_res = tree_bins(w, s, &s.home_repo, repo, head);
            let lent = match &tree_res {
                Ok(Some(dir)) => {
                    let tree = w
                        .git
                        .rev_parse(repo, &format!("{head}^{{tree}}"))
                        .unwrap_or_default();
                    Ok(Some((
                        dir.clone(),
                        format!("{head}'s tree {tree} is release {{rel}}'s"),
                    )))
                }
                _ => lent_bins(w, s, &s.home_repo, repo, head)
                    .map(|o| o.map(|d| (d, format!("{head} is text-only from release {{rel}}")))),
            };
            match lent {
                Ok(Some((dir, why))) => {
                    let rel = dir
                        .parent()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let bound = match source_commit(w, s, repo, &rel) {
                        Ok(c) if c != rel => format!(", bound to {c}"),
                        _ => String::new(),
                    };
                    w.err(format!(
                        "queue land-local: {}: its release takes {rel}'s tested binaries ({}{bound})",
                        why.replace("{rel}", &rel),
                        dir.display()
                    ));
                    dir
                }
                Ok(None) => return Err(format!("no binaries to ship for {}", s.home_repo)),
                Err(why) => {
                    let tree_why = tree_res
                        .err()
                        .map(|e| format!(", or a head whose tree is a release's ({e})"))
                        .unwrap_or_default();
                    return Err(format!(
                        "--worktree <round worktree> is required to land {} (its release ships the round's own tested build, law-deploy-the-tested-artifacts){tree_why}, or a head whose diff from the release in force is text only: {why}",
                        s.home_repo
                    ));
                }
            }
        }
    };
    Ok(super::deploy::Plan {
        repo: repo.to_path_buf(),
        landref: landref.to_string(),
        releases,
        run: s.run.clone(),
        bins: Some(bins),
        db: s.db.clone(),
        fault_marker: None,
    })
}

pub fn rollback_local(w: &World, repo: Option<&str>) -> i32 {
    if !czar_ok(w) {
        return FAIL;
    }
    let Ok(c) = resolve(w, "rollback-local", repo) else {
        return FAIL;
    };
    let Ok(path) = repo_path(w, "rollback-local", &c) else {
        return FAIL;
    };
    if c.r.mode != LandMode::QueueLocal {
        w.err(format!(
            "queue rollback-local: repo is not in queue.local mode (mode={})",
            c.r.mode.as_str()
        ));
        return FAIL;
    }
    let Some(base) = c.r.landref.clone() else {
        w.err(format!(
            "queue rollback-local: cannot resolve landing ref for {}",
            c.r.name
        ));
        return FAIL;
    };
    let _g = if lock_held_by_caller(w) {
        None
    } else {
        match take_lock(w, "rollback-local", &c, "") {
            Ok(g) => g,
            Err(rc) => return rc,
        }
    };
    // Or a waiting activation could put back the release this is leaving.
    let _serial = crate::lock::activation_lock(&c.s.queue_dir, &c.r.name);
    let n = records::read_seq(&c.queue_file("round-seq"));
    if n < 2 {
        w.err(format!(
            "queue rollback-local: round-seq is {n} — no landed round to roll back to"
        ));
        return FAIL;
    }
    let Some(prev) = w
        .git
        .rev_parse(&path, &format!("refs/archive/rounds/{}", n - 1))
    else {
        w.err(format!(
            "queue rollback-local: refs/archive/rounds/{} has no archived head",
            n - 1
        ));
        return FAIL;
    };
    let releases_managed_apart = c.r.name == c.s.home_repo && c.s.home_ships_release == Some(false);
    if !releases_managed_apart {
        // Re-activate the previous round's release (§8 D13): it was published when that round
        // landed, so it is verified and activated as it stands — never rebuilt.
        let Some(releases) = c.s.releases.clone() else {
            w.err("queue rollback-local: SPIRA_RELEASES does not resolve — no release to roll back to");
            return FAIL;
        };
        if !super::deploy::release_in_force(&releases) {
            w.err(format!("queue rollback-local: no release is in force ({}/current is absent) — nothing to roll back", releases.display()));
            return FAIL;
        }
        if !releases.join(&prev).is_dir() {
            w.err(format!("queue rollback-local: no release {prev} in {} (pruned, or that round never published one)", releases.display()));
            return FAIL;
        }
        let plan = super::deploy::Plan {
            repo: path.clone(),
            landref: base.clone(),
            releases,
            run: c.s.run.clone(),
            bins: None,
            db: c.s.db.clone(),
            fault_marker: None,
        };
        if let Err(why) = super::deploy::verify(w, &plan, &prev)
            .and_then(|()| super::deploy::activate(w, &plan, &prev))
        {
            w.err(format!(
                "queue rollback-local: {why} — could not re-activate release {prev}; nothing changed"
            ));
            return FAIL;
        }
    }
    let base_ref = format!("refs/heads/{base}");
    match w.git.rev_parse(&path, &base) {
        Some(cur) => {
            if !super::move_ref(w, &c.r.name, &path, &base_ref, &prev, Some(&cur)) {
                w.err(format!("queue rollback-local: {base} moved concurrently — release rolled back but the ref did not"));
                return FAIL;
            }
        }
        None => {
            let _ = super::move_ref(w, &c.r.name, &path, &base_ref, &prev, None);
        }
    }
    let (mail, out) = if releases_managed_apart {
        (
            format!("{base} reset to {prev}."),
            format!("queue rollback-local: {base} reset to {prev}"),
        )
    } else {
        (
            format!("{base} reset to {prev} (release {prev} re-activated)."),
            format!("queue rollback-local: activated release {prev}, {base} reset to {prev}"),
        )
    };
    w.lib.notify(
        &c.s.mailbox,
        &c.r.name,
        &format!("local rollback (round {n} -> {})", n - 1),
        &mail,
    );
    w.out(out);
    OK
}
