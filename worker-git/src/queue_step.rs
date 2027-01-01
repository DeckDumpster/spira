//! queue.step's runners: what its observe reads from the registry, files and git, the forge reads
//! it plans, and the pushes, pull-request calls, queue records and unit legs it asks for.

use std::path::{Path, PathBuf};
use std::thread::{Scope, ScopedJoinHandle};
use std::time::Duration;

use deciders::queue_step::{
    pr_state_of, CheckRead, ForgeAnswer, ForgeAsk, ForgePlan, ObserveIn, PublishRec, Reads, Repo,
    RepoAnswer, RepoReads, RunRead, Snapshot, Step, NAME,
};
use runtime::event::EffectSpec;
use runtime::ports::{task_scope, Proc, ProcSpec, SysProc};
use spira_config::process::{cfg, cfg_parse};
use spira_config::repos::Registry;
use spira_store::lc_call::LcClient;

use crate::env::Env;

/// The forge reads for one open batch; `forge` is a verb and its args to the verb's stdout.
pub type ForgeRead<'a> = &'a (dyn Fn(&str, &[&str]) -> Result<String, String> + Sync);

/// What the plan reads of one batch's pull request: its state, its check when the state leaves
/// one to read, whether the check's failures are tests the flip rerun takes, and for a pending
/// check, the run it waits on.
pub type Planned = (String, Option<String>, bool, Option<RunRead>);

pub fn read_plan(forge: ForgeRead, plan: &Reads) -> Result<Planned, String> {
    let state = || forge("pr-state", &[&plan.pr]);
    let check = || forge("check-status", &[&plan.pr, &plan.branch]);
    let (pr_state, status) = if plan.check_regardless() {
        let (pr_state, status) = std::thread::scope(|s| {
            let status = alongside(s, check);
            (state(), joined(status))
        });
        (pr_state?, Some(status?))
    } else {
        let pr_state = state()?;
        let status = match plan.check_for(pr_state_of(&pr_state)) {
            CheckRead::Read => Some(check()?),
            CheckRead::Held(_) | CheckRead::Skip => None,
        };
        (pr_state, status)
    };
    let candidate = status
        .as_deref()
        .is_some_and(|s| queue::ops::verdict::flip_candidate(s).is_some());
    let run = match status.as_deref() {
        Some(s) if pending_with_a_listing(s) => run_of(forge, &plan.branch),
        _ => None,
    };
    Ok((pr_state, status, candidate, run))
}

/// `f` on a thread of `s`, its calls made for this thread's task and counted in its tally.
fn alongside<'s, T: Send + 's>(
    s: &'s Scope<'s, '_>,
    f: impl FnOnce() -> T + Send + 's,
) -> ScopedJoinHandle<'s, T> {
    let task = task_scope::current_task().unwrap_or_default();
    let tally = spira_config::bounded::tally();
    s.spawn(move || task_scope::as_task(&task, || spira_config::bounded::in_tally(tally, f)))
}

fn joined<T>(h: ScopedJoinHandle<'_, T>) -> T {
    h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// A pending answer that does not say the run listing was empty.
fn pending_with_a_listing(status: &str) -> bool {
    deciders::queue_step::Check::of(status) == deciders::queue_step::Check::Pending
        && !status.lines().any(|l| l.starts_with("no-run: "))
}

/// The branch's run id and its `run-metadata`, empty when that read failed.
pub(crate) fn listed_run(forge: ForgeRead, branch: &str) -> Option<(String, String)> {
    let id = forge("run-id", &[branch])
        .ok()
        .map(|o| o.trim().to_string())
        .filter(|id| !id.is_empty())?;
    let meta = forge("run-metadata", &[&id]).unwrap_or_default();
    Some((id, meta))
}

/// The branch's run, and what the forge reports of its age; none when no run is listed.
pub(crate) fn run_of(forge: ForgeRead, branch: &str) -> Option<RunRead> {
    let (id, meta) = listed_run(forge, branch)?;
    let (started, last_activity) = queue::ops::verdict::parse_run_metadata(&meta);
    Some(RunRead {
        timeout_sec: queue::ops::verdict::parse_declared_timeout(&meta).unwrap_or(0),
        id,
        started,
        last_activity,
    })
}

use queue::ports::Lc as _;

pub const ACTOR: &str = "queue.step";

pub fn step(spec: &EffectSpec) -> Result<Step, String> {
    serde_json::from_str(&spec.input).map_err(|e| format!("{}: bad input: {e}", spec.name))
}

pub fn registry() -> Result<Registry, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    Ok(Registry::from_env(Default::default(), &home))
}

pub fn root(reg: &Registry, repo: &str) -> Result<PathBuf, String> {
    reg.root(repo)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{repo}: the registry has no row for it"))
}

pub fn forge() -> Result<PathBuf, String> {
    cfg("SPIRA_FORGE").map(PathBuf::from)
}

/// One forge verb, in this process.
pub fn forge_call(
    repo: &Path,
    verb: &str,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<forge::client::Reply, String> {
    Ok(forge::client::run(
        &forge::client::route_of(&forge()?),
        verb,
        repo,
        args,
        input,
    ))
}

/// One git command in `dir`, a child through the Proc port; its stdout, or why it failed.
pub fn git(dir: &Path, args: &[&str], deadline: Duration) -> Result<String, String> {
    git_with(Path::new("git"), dir, args, deadline)
}

/// [`git`] through the given git program.
pub fn git_with(
    prog: &Path,
    dir: &Path,
    args: &[&str],
    deadline: Duration,
) -> Result<String, String> {
    git_through(&SysProc, prog, dir, args, deadline)
}

/// [`git_with`] through the given Proc port.
pub fn git_through(
    proc: &dyn Proc,
    prog: &Path,
    dir: &Path,
    args: &[&str],
    deadline: Duration,
) -> Result<String, String> {
    let mut all = vec!["-C".to_string(), dir.display().to_string()];
    all.extend(args.iter().map(|a| a.to_string()));
    let started = std::time::Instant::now();
    let mut spec = ProcSpec {
        prog: prog.display().to_string(),
        args: all,
        stdin: vec![],
        deadline,
    };
    let mut out = proc.run(&spec)?;
    if out.code != Some(0) {
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if clear_stale_lock(&stderr, dir) {
            spec.deadline = deadline.saturating_sub(started.elapsed());
            out = proc.run(&spec)?;
        }
    }
    if out.code == Some(0) {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Removes the stale lock `stderr` names and logs it; true when the command is worth running again.
fn clear_stale_lock(stderr: &str, dir: &Path) -> bool {
    if spira_config::git_lock::lock_in(stderr).is_none() {
        return false;
    }
    let resolved = cfg_parse::<u64>("SPIRA_GIT_LOCK_STALE_SECS")
        .and_then(|secs| cfg("SPIRA_RUN").map(|run| (secs, PathBuf::from(run))));
    match resolved {
        Ok((secs, run)) => {
            match spira_config::git_lock::recover(stderr, dir, secs, std::time::SystemTime::now()) {
                Some(line) => {
                    queue::ops::landing_log(&run, &line);
                    true
                }
                None => false,
            }
        }
        Err(e) => {
            eprintln!("a git lock is left in place: {e}");
            false
        }
    }
}

pub fn lc(socket: &Path) -> LcClient {
    LcClient::socket(socket)
}

fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

/// `queue/<repo>/<name>` as `key=value` lines.
pub fn queue_kv(
    e: &Env,
    repo: &str,
    name: &str,
) -> Option<std::collections::BTreeMap<String, String>> {
    let text = std::fs::read_to_string(e.queue_dir.join(repo).join(name)).ok()?;
    Some(
        text.lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect(),
    )
}
/// The registry, files, host memory and git: per `queue`/`queue.local` repo, its mode, the
/// standing publish record, the base the batch was sealed on and the land ref's head. What the
/// forge says and what the store holds are the decider's to ask for.
pub fn observe(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let reg = e.registry()?;
    let asked: ObserveIn =
        serde_json::from_str(&spec.input).map_err(|e| format!("{}: bad input: {e}", spec.name))?;
    let lc = queue::real::RealLc {
        bin: None,
        client: Some(lc(&e.lc_socket)),
    };
    let mut snap = Snapshot {
        repos: Default::default(),
        world_running: !e.run_dir.join("world.halted").exists(),
        batches_on_store: e.batches_on_store,
    };
    for name in reg.names().into_iter().filter(|n| reg.land_queued(n)) {
        let dir = root(&reg, &name)?;
        let publish_rec = queue_kv(e, &name, "publish").and_then(|kv| {
            Some(PublishRec {
                pr: kv.get("pr")?.trim_start_matches('#').parse().ok()?,
                head: kv.get("head").cloned().unwrap_or_default(),
                branch: kv.get("branch").cloned().unwrap_or_default(),
            })
        });
        let landref = spira_config::repos::landref(&reg, &name).unwrap_or_default();
        // Read in full: a local branch of the same name shadows the short remote one.
        let base_ref = match spira_config::repos::ref_remote_told(&landref, &dir.to_string_lossy())?
        {
            Some(remote) => format!(
                "refs/remotes/{remote}/{}",
                spira_config::repos::ref_branch(&landref)
            ),
            None => landref,
        };
        let base_sha = spira_config::git_refs::sha_of(&dir, &base_ref).unwrap_or_else(|| {
            e.git(&dir, &["rev-parse", &base_ref], Duration::from_secs(10))
                .unwrap_or_default()
        });
        let sealed_base = queue_kv(e, &name, "batch").and_then(|kv| kv.get("base").cloned());
        let mender_ended = asked
            .judgements
            .get(&name)
            .filter(|j| queue::ops::verdict::mender_ended(&lc, j))
            .cloned()
            .unwrap_or_default();
        let mended_inputs = match asked.judged_members.get(&name) {
            Some(members) if !mender_ended.is_empty() => {
                // The release `queue` resolves in: a leg its activation broke is run again.
                let program = spira_config::release_env::tool("queue")?;
                let program = std::fs::canonicalize(&program).unwrap_or(program.into());
                queue::ops::verdict::mended_inputs(
                    &lc,
                    members,
                    |id| {
                        spira_config::git_refs::sha_of(
                            std::path::Path::new(&dir),
                            &format!("refs/heads/spira/{id}"),
                        )
                    },
                    &program.display().to_string(),
                )
            }
            _ => String::new(),
        };
        snap.repos.insert(
            name.clone(),
            Repo {
                mode: reg.land(&name),
                publish_rec,
                base_sha,
                sealed_base,
                mender_ended,
                mended_inputs,
                ..Repo::default()
            },
        );
    }
    json(&snap)
}

/// The forge reads the decider planned: each open batch's pull request and check, and the
/// check of each standing publish record. No repository, and neither record of one, waits for
/// another's answer. Any read that fails fails the whole.
pub fn forge_read(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let ask: ForgeAsk =
        serde_json::from_str(&spec.input).map_err(|e| format!("{}: bad input: {e}", spec.name))?;
    let reg = e.registry()?;
    let mut repos = vec![];
    for (name, reads) in &ask.repos {
        repos.push((name, root(&reg, name)?, reads));
    }
    let port = &e.forge;
    let answer = std::thread::scope(|s| {
        let asked: Vec<_> = repos
            .into_iter()
            .map(|(name, dir, reads)| {
                let read = move || {
                    let forge = |verb: &str, args: &[&str]| {
                        port(&dir, verb, args, None).map(|r| r.stdout().unwrap_or_default())
                    };
                    repo_read(&forge, reads)
                };
                (name, alongside(s, read))
            })
            .collect();
        asked
            .into_iter()
            .map(|(name, said)| Ok((name.clone(), joined(said)?)))
            .collect::<Result<_, String>>()
            .map(|repos| ForgeAnswer { repos })
    })?;
    json(&answer)
}

/// What the forge says of one repository's open batch and standing publish.
fn repo_read(forge: ForgeRead, reads: &RepoReads) -> Result<RepoAnswer, String> {
    let (batch, publish) = std::thread::scope(|s| {
        let publish = reads.publish.as_ref().map(|(pr, branch)| {
            alongside(s, move || forge("check-status", &[&pr.to_string(), branch]))
        });
        let batch = match &reads.batch {
            Some(ForgePlan::Read(plan)) => Some(read_plan(forge, plan)),
            _ => None,
        };
        (batch, publish.map(joined))
    });
    let mut said = RepoAnswer::default();
    if let Some(batch) = batch {
        let (pr_state, status, candidate, run) = batch?;
        said.pr_state = Some(pr_state);
        said.status = status;
        said.candidate = candidate;
        said.run = run;
    }
    said.publish_status = publish.transpose()?;
    Ok(said)
}

/// `act`, which moves `refname` of `repo` to `new`, said on `ref/` once it has: a push says
/// the remote-tracking ref it updates.
pub fn moving(
    e: &Env,
    repo: &str,
    dir: &Path,
    refname: &str,
    new: &str,
    act: impl FnOnce() -> Result<String, String>,
) -> Result<(), String> {
    let old = spira_config::git_refs::sha_of(dir, refname);
    act()?;
    e.refs.moved(repo, refname, old.as_deref(), new);
    Ok(())
}

/// `act`, a fetch or push that may move the remote-tracking ref of `tracking` (`<remote>/<branch>`).
pub fn fetching<T>(
    refs: &spira_pub::refs::RefBus,
    repo: &str,
    dir: &Path,
    tracking: &str,
    act: impl FnOnce() -> T,
) -> T {
    refs.fetching(repo, dir, tracking, act)
}

/// A refused push's answer: [`deciders::queue_step::LANDED_ELSEWHERE`] when the sealed head is an ancestor of the remote
/// land ref as it reads now, otherwise the refusal itself.
pub fn refused_push_answer(
    proc: &dyn Proc,
    dir: &Path,
    remote: &str,
    branch: &str,
    head: &str,
    refusal: String,
) -> Result<String, String> {
    let git =
        |args: &[&str]| git_through(proc, Path::new("git"), dir, args, Duration::from_secs(30));
    let landed = git(&["fetch", remote, &format!("refs/heads/{branch}")])
        .and_then(|_| git(&["merge-base", "--is-ancestor", head, "FETCH_HEAD"]))
        .is_ok();
    if landed {
        Ok(deciders::queue_step::LANDED_ELSEWHERE.into())
    } else {
        Err(refusal)
    }
}

/// The fast-forward of the land ref to the batch's sealed head; non-fast-forward is refused.
pub fn push(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    let reg = e.registry()?;
    let dir = root(&reg, &s.repo)?;
    let landref = spira_config::repos::landref(&reg, &s.repo)
        .ok_or_else(|| format!("{}: no land ref", s.repo))?;
    match spira_config::repos::ref_remote_told(&landref, &dir.to_string_lossy())? {
        Some(remote) => {
            let branch = spira_config::repos::ref_branch(&landref);
            let pushed = moving(
                e,
                &s.repo,
                &dir,
                &format!("refs/remotes/{remote}/{branch}"),
                &s.head,
                || e.push(&dir, &[&remote, &format!("{}:refs/heads/{branch}", s.head)]),
            );
            return match pushed {
                Ok(()) => Ok("{}".into()),
                Err(refusal) => {
                    refused_push_answer(&*e.proc, &dir, &remote, &branch, &s.head, refusal)
                }
            };
        }
        None => {
            e.git(
                &dir,
                &["merge-base", "--is-ancestor", &landref, &s.head],
                Duration::from_secs(10),
            )
            .map_err(|_| {
                format!(
                    "{landref} is not an ancestor of {} — non-fast-forward, refused",
                    s.head
                )
            })?;
            let refname = format!("refs/heads/{landref}");
            moving(e, &s.repo, &dir, &refname, &s.head, || {
                e.git(
                    &dir,
                    &["update-ref", &refname, &s.head],
                    Duration::from_secs(10),
                )
            })?
        }
    };
    Ok("{}".into())
}

/// The batch's LANDED on the store, refused unless it is GREEN at that version or already
/// LANDED, so a land asked again succeeds.
pub fn land(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    land_on(
        &queue::real::RealLc {
            bin: None,
            client: Some(lc(&e.lc_socket)),
        },
        &step(spec)?,
    )
}

/// [`land`] through the given store.
pub fn land_on(lc: &queue::real::RealLc, s: &Step) -> Result<String, String> {
    if let Err((rc, why)) = lc.land_batch(&s.batch, &s.version.to_string(), ACTOR, &s.head) {
        let held = lc.batch_state(&s.batch).map(|(state, _)| state);
        let landed = held.as_deref() == Some("LANDED");
        let delivered = !s.members.is_empty()
            && s.members
                .iter()
                .all(|m| lc.delivered_sha(m).as_deref() == Some(s.head.as_str()));
        if !landed && !delivered {
            return Err(format!(
                "spira-lc land refused for {} (rc={rc}): {why}; the store holds it as {}",
                s.batch,
                held.as_deref().unwrap_or("unreadable")
            ));
        }
    }
    Ok("{}".into())
}

pub fn pr_close(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    let dir = root(&e.registry()?, &s.repo)?;
    let pr = s.pr.ok_or("no PR to close")?.to_string();
    let r = e.forge(&dir, "pr-close", &[&pr], None)?;
    r.ok()
        .then(|| "{}".to_string())
        .ok_or_else(|| format!("pr-close {pr}: {}", r.err.trim()))
}

pub fn cancel_runs(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    let dir = root(&e.registry()?, &s.repo)?;
    queue::ops::helpers::cancel_branch_runs(&forge()?, &dir, &s.branch, ACTOR)
        .then(|| "{}".to_string())
        .ok_or_else(|| format!("{}: not every run on {} was cancelled", s.repo, s.branch))
}

/// CI started on the batch branch by the forge's dispatch.
pub fn dispatch(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    let dir = root(&e.registry()?, &s.repo)?;
    let r = e.forge(&dir, "dispatch", &[&s.branch, ""], None)?;
    r.ok()
        .then(|| "{}".to_string())
        .ok_or_else(|| format!("dispatch {}: {}", s.branch, r.err.trim()))
}

/// The branch's last run, re-run once (`workflow-rerun`); the forge may decide against it.
pub fn rerun(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    let dir = root(&e.registry()?, &s.repo)?;
    let run = e
        .forge(&dir, "run-id", &[&s.branch], None)?
        .stdout()
        .map(|o| o.trim().to_string())
        .filter(|r| !r.is_empty())
        .ok_or_else(|| format!("no run on {}", s.branch))?;
    let r = e.forge(&dir, "workflow-rerun", &[&run], None)?;
    r.ok()
        .then(|| "{}".to_string())
        .ok_or_else(|| format!("workflow-rerun {run}: {}", r.err.trim()))
}

/// The queue's verdict pass on a batcher-owned red, as a unit keyed so `on_ran` matches it.
pub fn judgement(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    queue_leg_with(e, &s.unit, |bin| {
        deciders::queue_step::verdict_leg_argv(bin, &s.repo)
    })
}

/// `queue <args>`, as a unit: the queue's own verbs this task has no library entry for.
fn queue_leg(e: &Env, key: &str, args: &[&str]) -> Result<String, String> {
    queue_leg_with(e, key, |bin| {
        std::iter::once(bin)
            .chain(args.iter().map(|a| a.to_string()))
            .collect()
    })
}

/// [`queue_leg`] with the whole argv built from the binary's path.
fn queue_leg_with(
    e: &Env,
    key: &str,
    argv: impl FnOnce(String) -> Vec<String>,
) -> Result<String, String> {
    let bin = spira_config::release_env::tool("queue")?;
    e.start_unit(NAME, key, argv(bin), vec![], None)
}

pub fn eject(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    queue_leg(
        e,
        &format!("eject.{}.{}", s.batch, s.bead),
        &["eject", &s.bead, "--reason", &s.body, &s.repo],
    )
}

/// A closed or merged batch PR: the queue's verdict pass reconciles it (`ops/reconcile.rs`).
pub fn reconcile(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    let started = queue_leg(e, &s.unit, &["verdict", &s.repo])?;
    if let Err(why) = queue::ops::forge_batch::clear_pending(&e.queue_dir, &s.repo) {
        eprintln!("queue.step.reconcile: {} left in place: {why}", s.repo);
    }
    Ok(started)
}

pub fn sweep(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    queue_leg(e, &s.unit, &["batch", "sweep", "--repo", &s.repo])
}

/// `queue/<repo>/<subject>`, written whole.
pub fn record(e: &Env, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let s = step(spec)?;
    if s.subject.is_empty() || s.subject.contains('/') {
        return Err(format!("record: bad file name {:?}", s.subject));
    }
    let dir = e.queue_dir.join(&s.repo);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (tmp, path) = (
        dir.join(format!(".{}.tmp", s.subject)),
        dir.join(&s.subject),
    );
    std::fs::write(&tmp, format!("{}\n", s.body))
        .and_then(|_| std::fs::rename(&tmp, &path))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok("{}".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forge(status: &'static str) -> impl Fn(&str, &[&str]) -> Result<String, String> {
        move |verb, _| {
            Ok(match verb {
                "pr-state" => "OPEN".into(),
                _ => status.into(),
            })
        }
    }

    fn plan() -> Reads {
        Reads {
            pr: "41".into(),
            branch: "queue/b-1".into(),
            batcher_owned: true,
            held: None,
            check_when_ended: false,
        }
    }

    #[test_id(trk4dv2)]
    #[test]
    fn a_red_check_naming_tests_is_one_the_flip_rerun_takes_and_one_naming_a_suite_is_not() {
        let named = "red\nfailed-step: Tests\nstep-log: FAILED tests/test_a.py::test_one - boom\nstep-log: 1 failed";
        let (_, status, candidate, _) = read_plan(&forge(named), &plan()).unwrap();
        assert_eq!((status.as_deref(), candidate), (Some(named), true));
        let (_, _, candidate, _) = read_plan(&forge("red\nred-suite: unit"), &plan()).unwrap();
        assert!(!candidate);
    }

    /// The forge answering `status` to the check and `run_id`, `meta` to the run reads.
    fn running(
        status: &'static str,
        run_id: &'static str,
        meta: &'static str,
    ) -> impl Fn(&str, &[&str]) -> Result<String, String> {
        move |verb, _| {
            Ok(match verb {
                "pr-state" => "OPEN",
                "check-status" => status,
                "run-id" => run_id,
                "run-metadata" => meta,
                other => return Err(format!("unexpected {other}")),
            }
            .to_string())
        }
    }

    #[test_id(tmtwzw6)]
    #[test]
    fn a_pending_check_reads_the_run_it_waits_on_whoever_owns_the_batch_and_none_when_no_run_is_listed(
    ) {
        let meta =
            "run-status: in_progress\nstarted-at: 1000\nlast-activity: 1500\ntimeout-sec: 7200\n";
        let (_, _, _, run) = read_plan(&running("pending", "77\n", meta), &plan()).unwrap();
        let run = run.expect("the listed run is read");
        assert_eq!(
            (
                run.id.as_str(),
                run.started,
                run.last_activity,
                run.timeout_sec
            ),
            ("77", Some(1000), Some(1500), 7200)
        );
        let (_, _, _, none) = read_plan(&running("pending", "", ""), &plan()).unwrap();
        assert_eq!(none, None, "a failed listing names no run");
        let (_, _, _, empty) =
            read_plan(&running("pending\nno-run: Gate", "77", meta), &plan()).unwrap();
        assert_eq!(
            empty, None,
            "an empty listing is not asked of the run reads"
        );
        let hand = Reads {
            batcher_owned: false,
            ..plan()
        };
        let (_, _, _, owned) = read_plan(&running("pending", "77", meta), &hand).unwrap();
        assert_eq!(
            owned.map(|r| r.id),
            Some("77".into()),
            "a hand's run is read too"
        );
        let (_, _, _, concluded) = read_plan(&running("green", "77", meta), &plan()).unwrap();
        assert_eq!(concluded, None);
    }

    #[test_id(tc69fjd)]
    #[test]
    fn a_read_the_forge_fails_fails_the_plan() {
        let down = |_: &str, _: &[&str]| Err("forge unreachable".to_string());
        assert_eq!(read_plan(&down, &plan()).unwrap_err(), "forge unreachable");
    }

    use runtime::ports::ProcOutput;
    use std::sync::{Condvar, Mutex};

    /// The reads the forge has been asked so far, so one answer can be held for another call.
    #[derive(Default)]
    struct Begun(Mutex<Vec<String>>, Condvar);

    impl Begun {
        fn tell(&self, call: &str) {
            self.0.lock().unwrap().push(call.to_string());
            self.1.notify_all();
        }

        /// Returns once `call` has been asked; fails a forge that never is, rather than hang.
        fn await_call(&self, call: &str) -> Result<(), String> {
            let asked = self.0.lock().unwrap();
            let give_up = Duration::from_secs(20);
            let (_asked, waited) = self
                .1
                .wait_timeout_while(asked, give_up, |a| !a.iter().any(|c| c == call))
                .unwrap();
            match waited.timed_out() {
                false => Ok(()),
                true => Err(format!("{call} was never asked while this answer was held")),
            }
        }
    }

    /// The answer to `forge_read` over `repos`, whose forge holds each call `held` names until the
    /// call beside it has been asked.
    fn read_held(
        repos: &[(&str, RepoReads)],
        held: &'static [(&'static str, &'static str)],
        refused: Option<&'static str>,
    ) -> Result<ForgeAnswer, String> {
        let dir = testkit::TempDir::new("forge-read");
        let mut env = crate::run::tests::env(dir.path(), &Default::default());
        let map: String = repos
            .iter()
            .map(|(name, _)| format!("{name}|checkouts/{name}|queue|origin/main\n"))
            .collect();
        env.registry = Box::new(move || {
            Ok(Registry::new(
                Some(&map),
                &Default::default(),
                Path::new("no-home"),
            ))
        });
        let begun = Begun::default();
        env.forge = Box::new(move |repo, verb, _, _| {
            let call = format!(
                "{} {verb}",
                repo.file_name().unwrap_or_default().to_string_lossy()
            );
            begun.tell(&call);
            if task_scope::current_task().as_deref() != Some(ACTOR) {
                return Err(format!("{call} was made for no task"));
            }
            if let Some((_, until)) = held.iter().find(|(c, _)| *c == call) {
                begun.await_call(until)?;
            }
            if refused == Some(call.as_str()) {
                return Err(format!("{call}: forge unreachable"));
            }
            Ok(forge::client::Reply {
                code: 0,
                out: if verb == "pr-state" { "OPEN" } else { "green" }.into(),
                err: String::new(),
            })
        });
        let ask = ForgeAsk {
            repos: repos
                .iter()
                .map(|(name, reads)| (name.to_string(), reads.clone()))
                .collect(),
            ..Default::default()
        };
        let input = serde_json::to_string(&ask).unwrap();
        let spec = EffectSpec::keyed("read", "read", &input, 1);
        task_scope::as_task(ACTOR, || forge_read(&env, "read", &spec))
            .map(|a| serde_json::from_str(&a).unwrap())
    }

    fn reads(batch: Option<Reads>, publish: bool) -> RepoReads {
        RepoReads {
            batch: batch.map(ForgePlan::Read),
            publish: publish.then(|| (7, "publish/p".to_string())),
            ..Default::default()
        }
    }

    #[test_id(t7y29qt)]
    #[test]
    fn a_repository_whose_answer_is_held_back_does_not_keep_anothers_check_from_being_read() {
        let both = [
            ("app", reads(Some(plan()), false)),
            ("lib", reads(Some(plan()), false)),
        ];
        let answer = read_held(&both, &[("app pr-state", "lib check-status")], None).unwrap();
        for repo in ["app", "lib"] {
            assert_eq!(answer.repos[repo].status.as_deref(), Some("green"));
        }
    }

    #[test_id(tycotl7)]
    #[test]
    fn a_standing_publishs_check_is_read_without_waiting_for_the_batchs_reads() {
        let one = [("app", reads(Some(plan()), true))];
        let held = &[("app pr-state", "app check-status")];
        let answer = read_held(&one, held, None).unwrap();
        let said = &answer.repos["app"];
        assert_eq!(
            (said.status.as_deref(), said.publish_status.as_deref()),
            (Some("green"), Some("green"))
        );
        let why = read_held(&[("app", reads(None, true))], &[], Some("app check-status"));
        assert_eq!(why.unwrap_err(), "app check-status: forge unreachable");
    }

    #[test_id(tymsv0p)]
    #[test]
    fn a_check_read_whatever_the_pull_requests_state_does_not_wait_for_the_state() {
        let owed = Reads {
            check_when_ended: true,
            ..plan()
        };
        let one = [("app", reads(Some(owed), false))];
        let held = &[("app pr-state", "app check-status")];
        let answer = read_held(&one, held, None).unwrap();
        assert_eq!(answer.repos["app"].status.as_deref(), Some("green"));
        let why = read_held(&one, &[], Some("app check-status"));
        assert_eq!(why.unwrap_err(), "app check-status: forge unreachable");
    }

    /// git whose fetch succeeds and whose ancestry check answers `ancestor`; each run is told.
    struct Remote {
        ancestor: bool,
        fetch_ok: bool,
        said: Mutex<Vec<String>>,
    }

    impl Proc for Remote {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            let line = spec.args.join(" ");
            let code = if (line.contains("merge-base") && !self.ancestor)
                || (line.contains(" fetch ") && !self.fetch_ok)
            {
                1
            } else {
                0
            };
            self.said.lock().unwrap().push(line);
            Ok(ProcOutput {
                code: Some(code),
                stdout: vec![],
                stderr: vec![],
            })
        }
    }

    fn refused(ancestor: bool, fetch_ok: bool) -> (Result<String, String>, Vec<String>) {
        let git = Remote {
            ancestor,
            fetch_ok,
            said: Mutex::new(vec![]),
        };
        let answer = refused_push_answer(
            &git,
            Path::new("/checkout"), // not a path: a fake Proc never touches it
            "origin",
            "main",
            "head1",
            "worker-git: ! [rejected] (fetch first)".into(),
        );
        (answer, git.said.into_inner().unwrap())
    }

    #[test_id(tpr0001)]
    #[test]
    fn a_refused_push_whose_head_the_remote_land_ref_already_holds_is_answered_as_landed_elsewhere()
    {
        let (answer, said) = refused(true, true);
        assert_eq!(
            answer,
            Ok(deciders::queue_step::LANDED_ELSEWHERE.to_string())
        );
        assert!(
            said[0].ends_with("fetch origin refs/heads/main"),
            "{said:?}"
        );
        assert!(
            said[1].ends_with("merge-base --is-ancestor head1 FETCH_HEAD"),
            "{said:?}"
        );
    }

    #[test_id(tpr0002)]
    #[test]
    fn a_refused_push_whose_head_is_not_on_the_remote_land_ref_keeps_its_refusal() {
        let (answer, _) = refused(false, true);
        assert_eq!(
            answer,
            Err("worker-git: ! [rejected] (fetch first)".to_string())
        );
    }

    #[test_id(tpr0003)]
    #[test]
    fn a_refused_push_whose_remote_cannot_be_fetched_keeps_its_refusal() {
        let (answer, _) = refused(true, false);
        assert_eq!(
            answer,
            Err("worker-git: ! [rejected] (fetch first)".to_string())
        );
    }
}
