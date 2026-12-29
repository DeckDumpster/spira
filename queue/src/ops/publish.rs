//! queue.local's publish queue (DESIGN.md §2.2, §8 D4).

use std::collections::BTreeMap;

use super::{
    idents, landing_log, lock, lock_held_by_caller, repo_path, resolve, take_lock, title_line,
    Acquire, Ctx, World, FAIL, OK,
};
use crate::direct::{self, Ground, Hold, Missing, Moved, Outcome, Plan};
use crate::model::{LandMode, Member};
use crate::ports::Divergence;
use crate::records::{self, write_atomic, Kv};
use spira_config::local_pass;
use spira_config::PublishMode;

pub fn publish(w: &World, repo: Option<&str>) -> i32 {
    publish_with(w, repo, lock_held_by_caller(w))
}

/// Nothing of a restored repository is published until its items' commits are looked up.
fn looked_up(w: &World, label: &str, repo: &str) -> Result<(), i32> {
    w.lc.fresh_read(&["list", "--unexamined", "--repo", repo])
        .map(drop)
        .map_err(|e| {
            w.err(format!("queue {label}: {e}"));
            FAIL
        })
}

/// `lock_held`: the caller (to-forge, or SPIRA_QUEUE_LOCK_HELD=1) already holds the lock.
pub fn publish_with(w: &World, repo: Option<&str>, lock_held: bool) -> i32 {
    let Ok(c) = resolve(w, "publish", repo) else {
        return FAIL;
    };
    let Ok(path) = repo_path(w, "publish", &c) else {
        return FAIL;
    };
    let name = c.r.name.clone();
    if c.r.mode != LandMode::QueueLocal {
        w.err(format!(
            "queue publish: repo is not in queue.local mode (mode={})",
            c.r.mode.as_str()
        ));
        return FAIL;
    }
    let Some(base) = c.r.landref.clone() else {
        w.err(format!(
            "queue publish: cannot resolve landing ref for {name}"
        ));
        return FAIL;
    };
    if c.r.ref_remote(&base).is_some() {
        w.err(format!("queue publish: {name} resolves to a remote-tracking ref ({base}) — not a queue.local base"));
        return FAIL;
    }
    if c.r.unpublished {
        w.out(format!(
            "queue publish: {name} is declared unpublished — skipped"
        ));
        return OK;
    }
    if let Some(stop) = spira_config::scoped_stop::stop_for(&c.s.run, &name, "publish") {
        w.out(format!(
            "queue publish: {name} publish lane stopped on purpose by {} ({}) — no publish PR opened; lift with: world.sh unpause --repo {name} --lanes publish",
            stop.owner, stop.reason
        ));
        return OK;
    }
    let Some((remote, forge_branch)) = c.r.publish.clone() else {
        w.err(format!(
            "queue publish: cannot resolve a forge target for {name}"
        ));
        return FAIL;
    };
    if idents(
        w,
        "publish",
        &[
            ("remote", &remote),
            ("forge branch", &forge_branch),
            ("base", &base),
        ],
    )
    .is_err()
    {
        return FAIL;
    }
    if let Err(rc) = looked_up(w, "publish", &name) {
        return rc;
    }
    let _g = if lock_held {
        None
    } else {
        match take_lock(w, "publish", &c, "") {
            Ok(g) => g,
            Err(rc) => return rc,
        }
    };
    let push_mode = c.r.publish_mode == PublishMode::Push;
    let pfile = c.queue_file("publish");
    if let Ok(Some(kv)) = records::read_kv(&pfile) {
        w.err(format!(
            "queue publish: a publish PR is already open for {name} (pr={}) — settle it first",
            kv.get("pr").unwrap_or("")
        ));
        return FAIL;
    }
    if let Err(why) = super::fetch(w, &c.r.name, &path, &remote, &forge_branch) {
        w.err(format!(
            "queue publish: could not fetch {remote}/{forge_branch}: {why}"
        ));
        return FAIL;
    }
    let Some(forge_sha) = w
        .git
        .rev_parse(&path, &format!("refs/remotes/{remote}/{forge_branch}"))
    else {
        w.err(format!(
            "queue publish: cannot resolve {remote}/{forge_branch}"
        ));
        return FAIL;
    };
    let Some(head_sha) = w.git.rev_parse(&path, &base) else {
        w.err(format!("queue publish: cannot resolve {base}"));
        return FAIL;
    };
    match w.lib.divergence(
        &c.s.mailbox,
        &c.s.queue_dir,
        &name,
        &path,
        &forge_sha,
        &head_sha,
    ) {
        Divergence::Ancestor => {}
        Divergence::Diverged(foreign) if push_mode => {
            w.err(format!(
                "queue publish: {remote}/{forge_branch} ({forge_sha}) is not an ancestor of {base} ({head_sha}) — refusing a non-fast-forward push (something else moved the remote; foreign range {foreign})"
            ));
            return FAIL;
        }
        Divergence::Diverged(foreign) => {
            w.err(format!(
                "queue publish: {remote}/{forge_branch} is not an ancestor of {base} — refusing to publish (something else moved the forge; foreign range {foreign})"
            ));
            return FAIL;
        }
        Divergence::CannotCheck(why) => {
            w.err(format!("queue publish: cannot check whether {remote}/{forge_branch} is an ancestor of {base} — refusing to publish: {why}"));
            return FAIL;
        }
    }
    if forge_sha == head_sha {
        let short: String = head_sha.chars().take(12).collect();
        w.out(format!("queue publish: nothing to publish for {name} ({remote}/{forge_branch} already at {short})"));
        return OK;
    }

    let plan = Plan {
        repo: name.clone(),
        remote: remote.clone(),
        branch: forge_branch.clone(),
        expect: forge_sha.clone(),
        head: head_sha.clone(),
    };
    let ground = OnWorld {
        w,
        c: &c,
        label: "queue publish",
    };
    if push_mode {
        return publish_direct(w, &ground, &plan, &base);
    }
    match ground
        .target(&name)
        .and_then(|t| direct::hold(&ground, &plan, &t))
    {
        Ok(Some(Hold::Red { fix_forward })) => {
            w.out(format!("queue publish: waiting on fix-forward {fix_forward} for {name} — {base} has not moved past the red head"));
            return OK;
        }
        Ok(_) => {}
        Err(e) => {
            w.err(format!("queue publish: {e}"));
            return FAIL;
        }
    }

    let members = match range_members(w, &path, &forge_sha, &head_sha) {
        Ok(m) => m,
        Err(e) => {
            w.err(format!(
                "queue publish: cannot read {forge_sha}..{head_sha}: {e} — refusing"
            ));
            return FAIL;
        }
    };
    let seed_only = w
        .git
        .log_range(&path, &format!("{forge_sha}..{head_sha}"))
        .is_ok_and(|range| direct::registration_only(&c.s.queue_dir, &name, &range));
    if members.is_empty() && !seed_only {
        w.err(format!("queue publish: {name} has new commits on {base} but none landed a bead (no land commit, and no bead the store records LANDED at a tip in the range) — refusing"));
        return FAIL;
    }

    if !seed_only {
        let who = w.env.var("USER").unwrap_or_else(|| "unknown".into());
        let override_reason = w.env.var(local_pass::OVERRIDE_ENV);
        match local_pass::check(
            &c.s.run,
            local_pass::Kind::FullSuite,
            &head_sha,
            override_reason.as_deref(),
            &who,
            &w.clock.now().to_string(),
        ) {
            Ok(local_pass::Verdict::Passed) => {}
            Ok(local_pass::Verdict::Overridden(why)) => {
                w.out(format!("queue publish: full-suite local-pass check for {head_sha} OVERRIDDEN by {who}: {why}"));
                landing_log(
                    &c.s.run,
                    &format!(
                        "QUEUE PUBLISH_OVERRIDE {} repo={name} head={head_sha} by={who}",
                        w.clock.now()
                    ),
                );
            }
            Err(why) => {
                w.err(format!(
                    "queue publish: refusing to open a publish PR for {head_sha}: {why}"
                ));
                return FAIL;
            }
        }
    }

    let open = open_publish_at(w, &c, &path, &remote, &head_sha);
    if let Some((pr, branch)) = open {
        let rec = publish_record(
            &pr,
            &head_sha,
            &forge_sha,
            &members,
            w.clock.now(),
            &branch,
            &remote,
            &forge_branch,
        );
        if let Err(e) = write_atomic(&pfile, &rec.render()) {
            w.err(format!("queue publish: {e}"));
            return FAIL;
        }
        landing_log(
            &c.s.run,
            &format!(
                "QUEUE PUBLISH_ADOPTED {} repo={name} pr={pr} branch={branch} closed=0",
                w.clock.now()
            ),
        );
        w.out(format!(
            "queue publish: PR {pr} ({branch}) is already open at {head_sha} — adopted, no second PR opened"
        ));
        return OK;
    }

    if let Err(e) = super::batch::write_deny_list_variable(w, &c, &path, &head_sha) {
        w.err(format!("queue publish: {e} — nothing pushed"));
        return FAIL;
    }

    let stamp = w.clock.stamp();
    let branch = format!("spira/publish/{stamp}");
    if !super::push(
        w,
        &c.r.name,
        &path,
        &remote,
        &format!("{head_sha}:refs/heads/{branch}"),
    ) {
        w.err(format!("queue publish: could not push {branch}"));
        return FAIL;
    }
    let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    let titles = w.bd.show(&ids).unwrap_or_default();
    let mut body = format!(
        "Publish queue: {} bead(s) landed on {base} since the last publish, for {name}.\n\n",
        ids.len()
    );
    body.push_str(&format!(
        "These commits already fast-forwarded {base} locally; CI here is confirmation, not the gate. A red run files a fix-forward bead — it never rolls back production.\n\n"
    ));
    for id in &ids {
        body.push_str(&format!("- {id} — {}\n", title_line(&titles, id)));
    }
    let title = format!("publish: {} bead(s) for {name}", ids.len());
    let pr = match w.forge.pr_create(
        &c.s.forge,
        &path,
        &branch,
        &forge_branch,
        &title,
        body.trim_end_matches('\n'),
    ) {
        Ok(pr) => pr,
        Err(e) => {
            w.err(format!(
                "queue publish: forge pr-create failed for {branch}: {e}"
            ));
            return FAIL;
        }
    };
    if pr.is_empty() {
        w.err(format!(
            "queue publish: forge returned no PR number for {branch}"
        ));
        return FAIL;
    }
    let opened = w.clock.now();
    let rec = publish_record(
        &pr,
        &head_sha,
        &forge_sha,
        &members,
        opened,
        &branch,
        &remote,
        &forge_branch,
    );
    if let Err(e) = write_atomic(&pfile, &rec.render()) {
        w.err(format!("queue publish: {e}"));
        return FAIL;
    }
    landing_log(
        &c.s.run,
        &format!(
            "QUEUE PUBLISH {opened} repo={name} pr={pr} members={}",
            ids.len()
        ),
    );
    w.out(format!(
        "queue publish: PR {pr} opened — {} bead(s) since last publish ({branch})",
        ids.len()
    ));
    OK
}

/// The world `queue publish` runs in, as the direct-publication engine reads and writes it.
pub(super) struct OnWorld<'a> {
    pub w: &'a World<'a>,
    pub c: &'a Ctx,
    /// What a line this prints is prefixed with.
    pub label: &'static str,
}

impl Ground for OnWorld<'_> {
    fn run_dir(&self) -> &std::path::Path {
        &self.c.s.run
    }
    fn queue_dir(&self) -> &std::path::Path {
        &self.c.s.queue_dir
    }
    fn verdicts_dir(&self) -> std::path::PathBuf {
        super::land::verdicts_dir(self.w, &self.c.s)
    }
    fn now(&self) -> u64 {
        self.w.clock.now()
    }
    fn target(&self, repo: &str) -> Result<direct::Target, String> {
        let r = &self.c.r;
        let dir = r
            .path
            .clone()
            .ok_or_else(|| format!("no such repo: {repo}"))?;
        let (remote, branch) = r
            .publish
            .clone()
            .ok_or_else(|| format!("cannot resolve a forge target for {repo}"))?;
        Ok(direct::Target {
            dir,
            remote,
            branch,
            push_mode: r.publish_mode == PublishMode::Push,
            unpublished: r.unpublished,
            landref: r.landref.clone(),
        })
    }
    fn rev(&self, dir: &std::path::Path, rev: &str) -> Result<Option<String>, String> {
        Ok(self.w.git.rev_parse(dir, rev))
    }
    fn ancestor(&self, dir: &std::path::Path, a: &str, b: &str) -> Result<bool, String> {
        self.w.git.ancestry(dir, a, b)
    }
    fn log_range(
        &self,
        dir: &std::path::Path,
        range: &str,
    ) -> Result<Vec<crate::model::RangeCommit>, String> {
        self.w.git.log_range(dir, range)
    }
    fn remote_tip(
        &self,
        dir: &std::path::Path,
        remote: &str,
        branch: &str,
    ) -> Result<Option<String>, String> {
        self.w.git.remote_tip(dir, remote, branch)
    }
    fn fetch(&self, dir: &std::path::Path, remote: &str, branch: &str) -> Result<(), String> {
        super::fetch(self.w, &self.c.r.name, dir, remote, branch)
    }
    fn push_leased(&self, dir: &std::path::Path, plan: &Plan) -> Result<(), String> {
        let refname = format!("refs/remotes/{}/{}", plan.remote, plan.branch);
        super::saying(self.w, &plan.repo, dir, &refname, || {
            self.w.lib.push_leased(
                dir,
                &plan.remote,
                &format!("{}:refs/heads/{}", plan.head, plan.branch),
                &plan.branch,
                &plan.expect,
            )
        })
    }
    fn members(&self, dir: &std::path::Path, expect: &str, head: &str) -> Result<usize, String> {
        range_members(self.w, dir, expect, head).map(|m| m.len())
    }
    fn fix_forward_live(&self, bead: &str) -> bool {
        self.w.lib.bead_live(bead)
    }
    fn round_policy(
        &self,
        repo: &str,
    ) -> Result<Option<spira_config::check_policy::CheckPolicy>, String> {
        super::land::round_policy(self.w, repo)
    }
    fn note(&self, line: &str) {
        self.w.out(format!("{}: {line}", self.label));
    }
    fn grep_files(
        &self,
        dir: &std::path::Path,
        rev: &str,
        needle: &str,
        glob: &str,
    ) -> Result<Vec<String>, String> {
        self.w.git.grep_files(dir, rev, needle, glob)
    }
    fn read_at(
        &self,
        dir: &std::path::Path,
        rev: &str,
        path: &str,
    ) -> Result<Option<String>, String> {
        self.w.git.read_at(dir, rev, path)
    }
    fn deny_snapshot(&self, at: u64) -> Result<String, String> {
        self.w.scripts.deny_list(at)
    }
    fn variable_set(&self, dir: &std::path::Path, name: &str, value: &str) -> Result<(), String> {
        self.w.forge.variable_set(&self.c.s.forge, dir, name, value)
    }
}

/// A direct publication, settled or refused; every refusal says what was expected and found.
fn publish_direct(w: &World, ground: &OnWorld, plan: &Plan, base: &str) -> i32 {
    let who = w.env.var("USER").unwrap_or_else(|| "unknown".into());
    let over = direct::Override {
        reason: w.env.var(local_pass::OVERRIDE_ENV),
        who: who.clone(),
    };
    let name = &plan.repo;
    match direct::apply(ground, plan, Some(&over)) {
        Ok(Outcome::Settled { overridden, .. }) => {
            if let Some(why) = overridden {
                w.out(format!(
                    "queue publish: full-suite local-pass check for {} OVERRIDDEN by {who}: {why}",
                    plan.head
                ));
            }
            w.out(format!(
                "queue publish: pushed {name} {base} ({}) to {}/{}, was {}",
                plan.head, plan.remote, plan.branch, plan.expect
            ));
            OK
        }
        Ok(Outcome::Dropped(moved)) => {
            let what = match &moved {
                Moved::Diverged { .. } => "refusing a non-fast-forward push",
                _ => "nothing pushed",
            };
            w.err(format!("queue publish: {moved} — {what}"));
            FAIL
        }
        Ok(Outcome::Held(Hold::Unpublished)) => {
            w.out(format!(
                "queue publish: {name} is declared unpublished — skipped"
            ));
            OK
        }
        Ok(Outcome::Held(Hold::Stopped(why))) => {
            w.out(format!("queue publish: {name} publish lane stopped on purpose by {why} — nothing pushed; lift with: world.sh unpause --repo {name} --lanes publish"));
            OK
        }
        Ok(Outcome::Held(Hold::Record(pr))) => {
            w.err(format!("queue publish: a publish PR is already open for {name} (pr={pr}) — settle it first"));
            FAIL
        }
        Ok(Outcome::Held(Hold::Red { fix_forward })) => {
            w.out(format!("queue publish: waiting on fix-forward {fix_forward} for {name} — {base} has not moved past the red head"));
            OK
        }
        Ok(Outcome::Missing(Missing::NoBead { range })) => {
            w.err(format!("queue publish: {name} has new commits on {base} ({range}) but none landed a bead (no land commit, and no bead the store records LANDED at a tip in the range) — refusing"));
            FAIL
        }
        Ok(Outcome::Missing(Missing::Evidence { why, .. })) => {
            w.err(format!(
                "queue publish: refusing to publish {}: {why}",
                plan.head
            ));
            FAIL
        }
        Err(e) => {
            w.err(format!("queue publish: {e}"));
            FAIL
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_record(
    pr: &str,
    head: &str,
    base: &str,
    members: &[Member],
    opened: u64,
    branch: &str,
    remote: &str,
    forge_branch: &str,
) -> Kv {
    let mut rec = Kv::default();
    for (k, v) in [
        ("pr", pr.to_string()),
        ("head", head.to_string()),
        ("base", base.to_string()),
        ("members", crate::model::render_members(members)),
        ("opened", opened.to_string()),
        ("branch", branch.to_string()),
        ("remote", remote.to_string()),
        ("forge_branch", forge_branch.to_string()),
    ] {
        rec.push(k, &v);
    }
    rec
}

/// An open publish PR whose branch is already at `head`: a second publisher got there first,
/// and opening another would start a run that cancels this one's.
fn open_publish_at(
    w: &World,
    c: &Ctx,
    path: &std::path::Path,
    remote: &str,
    head: &str,
) -> Option<(String, String)> {
    w.forge
        .publish_prs(&c.s.forge, path)?
        .into_iter()
        .find(|(_, branch)| {
            idents(w, "publish", &[("branch", branch)]).is_ok()
                && super::fetch(w, &c.r.name, path, remote, branch).is_ok()
                && w.git
                    .rev_parse(path, &format!("refs/remotes/{remote}/{branch}"))
                    .as_deref()
                    == Some(head)
        })
}

/// The members of forge..head: land commits, and beads the store records LANDED at a tip in range.
pub fn range_members(
    w: &World,
    path: &std::path::Path,
    forge: &str,
    head: &str,
) -> Result<Vec<Member>, String> {
    let commits = w.git.log_range(path, &format!("{forge}..{head}"))?;
    let ids = crate::publish_range::candidate_ids(&commits);
    let states: BTreeMap<_, _> = match w.lc.bead_rows_of(&ids) {
        Ok(rows) => rows.into_iter().map(|r| (r.bead_id.clone(), r)).collect(),
        Err(e) => {
            let land: Vec<_> = commits
                .iter()
                .filter_map(|c| crate::publish_range::land_id(&c.subject))
                .collect();
            if ids.iter().any(|i| !land.contains(&i.as_str())) {
                return Err(format!(
                    "the lifecycle store could not say which beads landed: {e}"
                ));
            }
            BTreeMap::new()
        }
    };
    let in_range = |t: &str| {
        crate::ident::check("tip", t).is_ok()
            && w.git.commit_exists(path, t)
            && w.git.is_ancestor(path, t, head)
            && !w.git.is_ancestor(path, t, forge)
    };
    Ok(crate::publish_range::members(&commits, &states, &in_range))
}

/// What a publish pass does about the repository's publish PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settle {
    Wait,
    Supersede,
    Retire,
    Open,
    /// The run's suites job was cancelled or timed out on the same head: run the whole workflow again.
    Rerun,
    /// The rerun was untested too: tell a human, once.
    Alarm,
    /// Already alarmed; the record waits for a hand.
    Parked,
    /// No gate run on the branch past the bound and local has not moved: start its CI once.
    StartCi,
}

/// The open publish PR as the pass saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pr {
    Open { ci: Ci, behind: bool, tries: u8 },
    Gone,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ci {
    Green,
    Red,
    /// The branch was never tested (a provision fault): its CI says nothing about the head.
    Untested,
    Pending,
    /// The forge listed the branch's gate runs and there were none. `past`: the bound since the
    /// PR opened (or its CI was started) has run out; `started`: Spira already started its CI.
    NoRun {
        past: bool,
        started: bool,
    },
}

pub fn ci_of(status: &str) -> Ci {
    match super::verdict::normalize_status(status.lines().next().unwrap_or("").trim()) {
        "green" => Ci::Green,
        "red" => Ci::Red,
        "harness_fault" => Ci::Untested,
        _ if status.lines().any(|l| l.starts_with("no-run: ")) => Ci::NoRun {
            past: false,
            started: false,
        },
        _ => Ci::Pending,
    }
}

/// `tries`: 0 never rerun, 1 rerun once, 2 and alarmed.
/// None: no publish PR on record. A PR whose CI is not concluded, or concluded green, is
/// left to the verdict pass; only a concluded-red or untested head that local has moved
/// past is superseded (law-a-retry-must-change-an-input: the republish carries a new head).
pub fn decide(pr: Option<Pr>) -> Settle {
    match pr {
        None => Settle::Open,
        Some(Pr::Gone) => Settle::Retire,
        Some(Pr::Unknown) => Settle::Wait,
        Some(Pr::Open {
            ci: Ci::Red | Ci::Untested,
            behind: true,
            ..
        }) => Settle::Supersede,
        Some(Pr::Open {
            ci: Ci::NoRun { past: true, .. },
            behind: true,
            ..
        }) => Settle::Supersede,
        Some(Pr::Open {
            ci:
                Ci::NoRun {
                    past: true,
                    started: false,
                },
            ..
        }) => Settle::StartCi,
        Some(Pr::Open {
            ci: Ci::NoRun { past: true, .. },
            ..
        }) => Settle::Parked,
        Some(Pr::Open {
            ci: Ci::Untested,
            tries: 0,
            ..
        }) => Settle::Rerun,
        Some(Pr::Open {
            ci: Ci::Untested,
            tries: 1,
            ..
        }) => Settle::Alarm,
        Some(Pr::Open {
            ci: Ci::Untested, ..
        }) => Settle::Parked,
        Some(Pr::Open { .. }) => Settle::Wait,
    }
}

/// `queue publish-settle [<repo>]`: settle a stale publish PR, then publish; every
/// queue.local repository when none is named.
pub fn publish_settle(w: &World, repo: Option<&str>) -> i32 {
    let names = match repo {
        Some(r) => vec![r.to_string()],
        None => match w.lib.repos() {
            Ok(n) => n,
            Err(e) => {
                w.err(format!(
                    "queue publish-settle: cannot list repositories: {e}"
                ));
                return FAIL;
            }
        },
    };
    let mut rc = OK;
    for name in names {
        let Ok(c) = resolve(w, "publish-settle", Some(&name)) else {
            rc = FAIL;
            continue;
        };
        if c.r.mode != LandMode::QueueLocal {
            if repo.is_some() {
                w.err(format!(
                    "queue publish-settle: {name} is not in queue.local mode (mode={})",
                    c.r.mode.as_str()
                ));
                rc = FAIL;
            }
            continue;
        }
        if let Err(e) = looked_up(w, "publish-settle", &name) {
            rc = e;
            continue;
        }
        if c.r.unpublished {
            w.out(format!(
                "{} publish-settle {name}: declared unpublished — skipped",
                w.clock.now()
            ));
            continue;
        }
        if settle_repo(w, &c) != OK {
            rc = FAIL;
        }
    }
    rc
}

fn settle_repo(w: &World, c: &Ctx) -> i32 {
    let name = c.r.name.clone();
    let Ok(path) = repo_path(w, "publish-settle", c) else {
        return FAIL;
    };
    if idents(w, "publish-settle", &[("repo", &name)]).is_err() {
        return FAIL;
    }
    let _g = match lock::try_lock(&c.s.queue_dir, &name) {
        Acquire::Held(g) => g,
        Acquire::Busy => {
            w.out(format!("{} publish-settle {name}: another queue operation holds the lock; retry on the next tick", w.clock.now()));
            return OK;
        }
        Acquire::Unopenable => {
            w.err(format!(
                "queue publish-settle: cannot open lock file for {name}"
            ));
            return FAIL;
        }
    };
    if c.r.publish_mode == PublishMode::Push {
        w.out(format!(
            "{} publish-settle {name}: publish mode is push -> Open",
            w.clock.now()
        ));
        return publish_with(w, Some(&name), true);
    }
    let pfile = c.queue_file("publish");
    let mut kv = records::read_kv(&pfile).ok().flatten();
    if kv.is_none() {
        match adopt_forge_publish(w, c, &path, &pfile) {
            Ok(false) => {}
            Ok(true) => {
                super::verdict::settle_publish(w, c, &path);
                kv = records::read_kv(&pfile).ok().flatten();
            }
            Err(()) => return FAIL,
        }
    }
    let pr = kv
        .as_ref()
        .map(|kv| observe(w, c, &path, kv, c.s.publish_no_run_secs));
    if matches!(
        pr,
        Some(Pr::Open {
            ci: Ci::NoRun { .. },
            ..
        })
    ) && c.s.publish_no_run_secs.is_none()
    {
        w.err(format!("queue publish-settle {name}: SPIRA_PUBLISH_NO_RUN_SECS does not resolve from this release's config registry — refusing"));
        return FAIL;
    }
    let action = decide(pr);
    let deferred_file = c.queue_file("publish-deferred");
    if matches!(action, Settle::Wait | Settle::Parked | Settle::Alarm) {
        let _ = std::fs::remove_file(&deferred_file);
    } else {
        let deferred = records::read_kv(&deferred_file)
            .ok()
            .flatten()
            .and_then(|kv| kv.get("ticks").and_then(|t| t.parse::<usize>().ok()))
            .unwrap_or(0);
        if round_pass_holds_hypervisor(w, c) {
            let Some(defer_max) = c.s.publish_defer_max else {
                w.err(format!("queue publish-settle {name}: SPIRA_PUBLISH_SETTLE_DEFER_MAX does not resolve from this release's config registry — refusing"));
                return FAIL;
            };
            if deferred < defer_max {
                let _ = records::write_atomic(&deferred_file, &format!("ticks={}\n", deferred + 1));
                w.out(format!("{} publish-settle {name}: a round pass holds the hypervisor; deferring {action:?} to the next tick", w.clock.now()));
                return OK;
            }
            w.out(format!("{} publish-settle {name}: deferred {deferred} ticks to round passes on the hypervisor; running {action:?} now", w.clock.now()));
        }
        let _ = std::fs::remove_file(&deferred_file);
    }
    let now = w.clock.now();
    let pr_no = kv
        .as_ref()
        .and_then(|k| k.get("pr"))
        .unwrap_or("")
        .to_string();
    w.out(format!(
        "{now} publish-settle {name}: pr={} -> {action:?}",
        if pr_no.is_empty() { "none" } else { &pr_no }
    ));
    if let (
        Settle::Wait | Settle::Parked,
        Some(Pr::Open {
            ci: Ci::NoRun { .. },
            ..
        }),
    ) = (action, &pr)
    {
        let branch = kv.as_ref().and_then(|k| k.get("branch")).unwrap_or("");
        w.out(format!(
            "{now} publish-settle {name}: waiting for a gate run on {branch}"
        ));
    }
    match action {
        Settle::Wait | Settle::Parked => OK,
        Settle::Rerun | Settle::Alarm => rerun_or_alarm(w, c, &path, &pfile, kv.as_ref(), action),
        Settle::StartCi => start_ci(w, c, &path, &pfile, kv.as_ref()),
        Settle::Open => publish_with(w, Some(&name), true),
        Settle::Retire | Settle::Supersede => {
            if action == Settle::Supersede {
                if matches!(
                    pr,
                    Some(Pr::Open {
                        ci: Ci::NoRun { .. },
                        ..
                    })
                ) {
                    let head = w
                        .git
                        .rev_parse(&path, c.r.landref.as_deref().unwrap_or(""))
                        .unwrap_or_default();
                    page_no_run(w, c, &pfile, kv.as_ref(), &format!("superseded for {head}"));
                }
                w.lib.cancel_runs(
                    &c.s.forge,
                    &path,
                    kv.as_ref().and_then(|k| k.get("branch")).unwrap_or(""),
                );
                w.forge.pr_close(&c.s.forge, &path, &pr_no);
            }
            let _ = std::fs::remove_file(&pfile);
            landing_log(
                &c.s.run,
                &format!("QUEUE PUBLISH_SUPERSEDED {now} repo={name} pr={pr_no} action={action:?}"),
            );
            publish_with(w, Some(&name), true)
        }
    }
}

/// An open `spira/publish/*` PR the record does not know is recorded (the newest; any older
/// one is closed), so the one-PR guard's refusal becomes settlement. Ok(true): adopted.
fn adopt_forge_publish(
    w: &World,
    c: &Ctx,
    path: &std::path::Path,
    pfile: &std::path::Path,
) -> Result<bool, ()> {
    let name = &c.r.name;
    let Some(mut open) = w.forge.publish_prs(&c.s.forge, path) else {
        w.err(format!("queue publish-settle: {name}: cannot list open publish PRs on the forge; continuing without adoption"));
        return Ok(false);
    };
    open.sort_by_key(|(n, _)| n.parse::<u64>().unwrap_or(0));
    let Some((pr, branch)) = open.pop() else {
        return Ok(false);
    };
    let Some((remote, forge_branch)) = c.r.publish.clone() else {
        return Ok(false);
    };
    let fail = |why: String| {
        w.err(format!("queue publish-settle: {name}: open publish PR {pr} ({branch}) is not in the record and cannot be adopted: {why}"));
        w.lib.notify(&c.s.mailbox, name, &format!("publish PR {pr} cannot be adopted"), &format!("PR {pr} ({branch}) is open for {name} but publish-settle has no record of it and could not adopt it: {why}"));
        Err(())
    };
    if idents(
        w,
        "publish-settle",
        &[
            ("remote", &remote),
            ("forge branch", &forge_branch),
            ("branch", &branch),
        ],
    )
    .is_err()
    {
        return Err(());
    }
    for name in [&branch, &forge_branch] {
        if let Err(why) = super::fetch(w, &c.r.name, path, &remote, name) {
            return fail(format!("could not fetch {remote}/{name}: {why}"));
        }
    }
    let (Some(head), Some(base)) = (
        w.git
            .rev_parse(path, &format!("refs/remotes/{remote}/{branch}")),
        w.git
            .rev_parse(path, &format!("refs/remotes/{remote}/{forge_branch}")),
    ) else {
        return fail(format!("cannot resolve {remote}/{branch}"));
    };
    let members = range_members(w, path, &base, &head).unwrap_or_default();
    let rec = publish_record(
        &pr,
        &head,
        &base,
        &members,
        w.clock.now(),
        &branch,
        &remote,
        &forge_branch,
    );
    if let Err(e) = write_atomic(pfile, &rec.render()) {
        w.err(format!("queue publish-settle: {e}"));
        return Err(());
    }
    for (n, _) in &open {
        w.forge.pr_close(&c.s.forge, path, n);
    }
    landing_log(
        &c.s.run,
        &format!(
            "QUEUE PUBLISH_ADOPTED {} repo={name} pr={pr} branch={branch} closed={}",
            w.clock.now(),
            open.len()
        ),
    );
    w.out(format!(
        "publish-settle {name}: adopted open publish PR {pr} ({branch}) from the forge"
    ));
    Ok(true)
}

/// Pages once per PR (`no_run_paged` on the record) that it has no CI run, and says what was done.
fn page_no_run(w: &World, c: &Ctx, pfile: &std::path::Path, kv: Option<&Kv>, act: &str) {
    let Some(mut rec) = kv.cloned() else {
        return;
    };
    if rec.get("no_run_paged").is_some() {
        return;
    }
    let name = &c.r.name;
    let now = w.clock.now();
    let pr = rec.get("pr").unwrap_or("").to_string();
    let branch = rec.get("branch").unwrap_or("").to_string();
    let idle = now.saturating_sub(
        rec.get("opened")
            .and_then(|o| o.parse::<u64>().ok())
            .unwrap_or(now),
    );
    rec.push("no_run_paged", &now.to_string());
    if let Err(e) = write_atomic(pfile, &rec.render()) {
        w.err(format!("queue publish-settle: {e}"));
        return;
    }
    w.lib.notify(
        &c.s.mailbox,
        name,
        &format!("publish PR {pr} for {name} has no CI run"),
        &format!("PR {pr} ({branch}) for {name} has had no gate run for {idle}s. Action: {act}."),
    );
}

fn start_ci(
    w: &World,
    c: &Ctx,
    path: &std::path::Path,
    pfile: &std::path::Path,
    kv: Option<&Kv>,
) -> i32 {
    let name = &c.r.name;
    let Some(mut rec) = kv.cloned() else {
        return OK;
    };
    let now = w.clock.now();
    let pr = rec.get("pr").unwrap_or("").to_string();
    let branch = rec.get("branch").unwrap_or("").to_string();
    if !w.forge.workflow_dispatch(&c.s.forge, path, &branch, "") {
        w.err(format!(
            "queue publish-settle: {name}: the forge refused to start CI on {branch} for PR {pr}"
        ));
        return FAIL;
    }
    rec.remove("ci_started");
    rec.push("ci_started", &now.to_string());
    if let Err(e) = write_atomic(pfile, &rec.render()) {
        w.err(format!("queue publish-settle: {e}"));
        return FAIL;
    }
    landing_log(
        &c.s.run,
        &format!("QUEUE PUBLISH_NO_RUN_START {now} repo={name} pr={pr} branch={branch}"),
    );
    w.out(format!(
        "publish-settle {name}: PR {pr} has no CI run — started one on {branch}"
    ));
    page_no_run(w, c, pfile, Some(&rec), "CI started by dispatch");
    OK
}

fn rerun_or_alarm(
    w: &World,
    c: &Ctx,
    path: &std::path::Path,
    pfile: &std::path::Path,
    kv: Option<&Kv>,
    action: Settle,
) -> i32 {
    let name = &c.r.name;
    let Some(mut rec) = kv.cloned() else {
        return OK;
    };
    let pr = rec.get("pr").unwrap_or("").to_string();
    let branch = rec.get("branch").unwrap_or("").to_string();
    if action == Settle::Rerun {
        let Some(run) = w.forge.run_id(&c.s.forge, path, &branch) else {
            w.err(format!(
                "queue publish-settle: {name}: no run id for {branch}; cannot rerun PR {pr}"
            ));
            return FAIL;
        };
        w.forge.workflow_rerun(&c.s.forge, path, &run, false);
        rec.remove("rerun");
        rec.push("rerun", &run);
        landing_log(
            &c.s.run,
            &format!(
                "QUEUE PUBLISH_RERUN {} repo={name} pr={pr} run={run}",
                w.clock.now()
            ),
        );
        w.out(format!("publish-settle {name}: PR {pr} run {run} was never tested (suites cancelled or timed out) — whole workflow rerun"));
    } else {
        rec.remove("alarmed");
        rec.push("alarmed", &w.clock.now().to_string());
        landing_log(
            &c.s.run,
            &format!(
                "QUEUE PUBLISH_UNTESTED {} repo={name} pr={pr}",
                w.clock.now()
            ),
        );
        w.lib.notify(
            &c.s.mailbox,
            name,
            &format!("publish PR {pr} untested after a rerun"),
            &format!("PR {pr} for {name} concluded without testing its head twice running (suites job cancelled or timed out). It will not be rerun again; look at the run and rerun or close it by hand."),
        );
    }
    match write_atomic(pfile, &rec.render()) {
        Ok(()) => OK,
        Err(e) => {
            w.err(format!("queue publish-settle: {e}"));
            FAIL
        }
    }
}

const LIVE_PHASES: [&str; 5] = ["vm", "build", "unit-build", "suites", "unit-tests"];
const PROGRESS_FRESH_SECS: u64 = 600;

/// A publish PR's CI provisions VMs beside the round VM and starves a pass on the local
/// hypervisor, so the cut waits. A pass counts as
/// running when the newest retained round progress is in a live phase and fresh, or its batch is CI_RUNNING; an
/// unreadable round record or batch state counts as running.
fn round_pass_holds_hypervisor(w: &World, c: &Ctx) -> bool {
    if progress_live(w, w.clock.now()) {
        return true;
    }
    let Ok(open) = crate::ops::round::live_records(w, c) else {
        return true;
    };
    open.iter()
        .filter_map(|kv| kv.get("batch_id"))
        .any(|batch| {
            w.lc.batch_state(batch)
                .is_none_or(|(s, _)| s == "CI_RUNNING")
        })
}

/// Whether the pass that wrote last, of all the open rounds', is still at work.
fn progress_live(w: &World, now: u64) -> bool {
    let passes = w
        .rounds
        .passes()
        .inspect_err(|e| w.err(format!("queue: no round pass can be read: {e}")))
        .unwrap_or_default();
    let Some(v) = spira_pub::round::newest(&passes) else {
        return false;
    };
    let live = v["phase"]
        .as_str()
        .is_some_and(|p| LIVE_PHASES.contains(&p));
    let at = v["updated_at"].as_u64().unwrap_or(0);
    live && now.saturating_sub(at) < PROGRESS_FRESH_SECS
}

fn observe(w: &World, c: &Ctx, path: &std::path::Path, kv: &Kv, no_run_secs: Option<u64>) -> Pr {
    let field = |k: &str| kv.get(k).unwrap_or("").to_string();
    let (pr, branch, head) = (field("pr"), field("branch"), field("head"));
    if pr.is_empty() || branch.is_empty() || head.is_empty() {
        return Pr::Unknown;
    }
    match w
        .forge
        .pr_state(&c.s.forge, path, &pr)
        .as_deref()
        .map(str::trim)
    {
        Some("open") => {}
        Some("closed" | "merged") => return Pr::Gone,
        _ => return Pr::Unknown,
    }
    let Some(base) = c.r.landref.as_deref() else {
        return Pr::Unknown;
    };
    let Some(local) = w.git.rev_parse(path, base) else {
        return Pr::Unknown;
    };
    let mut ci = ci_of(
        &w.forge
            .check_status(&c.s.forge, path, &pr, &branch)
            .unwrap_or_default(),
    );
    if let Ci::NoRun { .. } = ci {
        let stamp = |k: &str| kv.get(k).and_then(|v| v.parse::<u64>().ok());
        let since = stamp("ci_started").or_else(|| stamp("opened"));
        ci = Ci::NoRun {
            past: since
                .zip(no_run_secs)
                .is_some_and(|(t, bound)| w.clock.now().saturating_sub(t) >= bound),
            started: kv.get("ci_started").is_some(),
        };
    }
    let tries = if kv.get("alarmed").is_some() {
        2
    } else if kv.get("rerun").is_some() {
        1
    } else {
        0
    };
    Pr::Open {
        ci,
        behind: local != head,
        tries,
    }
}
