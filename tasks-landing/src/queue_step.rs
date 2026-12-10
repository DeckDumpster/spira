//! `queue.step`'s row: its decision is the `queue-step` decider's, called on the decider contract;
//! here are the runners that read the registry, files, git and the forge for it and make the
//! writes and unit legs it asks for.

use std::collections::BTreeMap;

use decider::Decider;
pub use deciders::queue_step::*;
use runtime::event::*;
#[cfg(test)]
use runtime::units::{Exit, UnitRan};
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, with the store reads it declares made by the scheduler.
pub fn registration(pinned: BTreeMap<String, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "queue.step.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, Config::new(pinned), wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("queue.step/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "repos",
        drop: &[],
    },
    runtime::rows::Part::Field("watch"),
];

/// The waits the carried body holds, one per waiting repo; a body that does not parse is named, never a panic.
pub fn waits(body: &str) -> Vec<runtime::engine::Wait> {
    let carry: Carry = if body.is_empty() {
        Carry::default()
    } else {
        match serde_json::from_str(body) {
            Ok(c) => c,
            Err(e) => {
                return vec![runtime::engine::Wait {
                    on: "host".into(),
                    id: "carry unreadable".into(),
                    pr: None,
                    repo: None,
                    since_ms: None,
                    ends_by: e.to_string(),
                }]
            }
        }
    };
    carry
        .repos
        .iter()
        .filter_map(|(repo, rc)| {
            let w = rc.waiting.as_ref()?;
            Some(runtime::engine::Wait {
                on: w.on.clone(),
                id: w.id.clone(),
                pr: w.pr,
                repo: Some(repo.clone()),
                since_ms: Some(w.since_ms),
                ends_by: w.ends_by.clone(),
            })
        })
        .collect()
}

/// The forge reads for one open batch; `forge` is a verb and its args to the verb's stdout.
pub type ForgeRead<'a> = &'a dyn Fn(&str, &[&str]) -> Result<String, String>;

/// What the plan reads of one batch's pull request: its state, its check when the state leaves
/// one to read, and whether the check's failures are tests the flip rerun takes.
pub fn read_plan(forge: ForgeRead, plan: &Reads) -> Result<(String, Option<String>, bool), String> {
    let pr_state = forge("pr-state", &[&plan.pr])?;
    let status = match plan.check_for(pr_state_of(&pr_state)) {
        CheckRead::Read => Some(forge("check-status", &[&plan.pr, &plan.branch])?),
        CheckRead::Held(_) | CheckRead::Skip => None,
    };
    let candidate = status
        .as_deref()
        .is_some_and(|s| queue::ops::verdict::flip_candidate(s).is_some());
    Ok((pr_state, status, candidate))
}

/// The plan for `b` made and carried out in one call.
pub fn read_forge(
    forge: ForgeRead,
    b: &mut OpenBatch,
    flip: &FlipRecord,
    mode: &str,
    rc: Option<&RepoCarry>,
) -> Result<(PrState, Check), String> {
    match plan_forge(b, flip, rc) {
        ForgePlan::Known(pr_state, check) => Ok((pr_state, check)),
        ForgePlan::Read(plan) => {
            let (pr_state, status, candidate) = read_plan(forge, &plan)?;
            let flip = FlipRecord { candidate, ..*flip };
            Ok(settle_forge(
                b,
                &flip,
                mode,
                &plan,
                pr_state_of(&pr_state),
                status.as_deref(),
            ))
        }
    }
}

/// The runners: forge verbs through `forge::client` (gh its only child), git as a child through
/// `runtime::ports::Proc`, the store over `spira-lc`'s socket, mail in-process, and the queue's
/// own verbs (`verdict`, `batch sweep`, `eject`) as unit legs.
pub mod edge {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use queue::ports::Lc as _;
    use runtime::ports::{Proc, ProcSpec, SysProc};
    use spira_config::process::{cfg, cfg_parse};
    use spira_config::repos::Registry;
    use spira_store::lc_call::LcClient;

    use super::{PublishRec, Repo, Snapshot, Step};
    use crate::Host;
    use runtime::event::EffectSpec;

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
        let spec = ProcSpec {
            prog: prog.display().to_string(),
            args: all,
            stdin: vec![],
            deadline,
        };
        let mut out = proc.run(&spec)?;
        if out.code != Some(0) {
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            if clear_stale_lock(&stderr, dir) {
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
            Ok((secs, run)) => match spira_config::git_lock::recover(
                stderr,
                dir,
                secs,
                std::time::SystemTime::now(),
            ) {
                Some(line) => {
                    queue::ops::landing_log(&run, &line);
                    true
                }
                None => false,
            },
            Err(e) => {
                eprintln!("a git lock is left in place: {e}");
                false
            }
        }
    }

    pub fn lc<E: Host>(e: &E) -> LcClient {
        LcClient::socket(e.lc_socket())
    }

    fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
        serde_json::to_string(v).map_err(|e| e.to_string())
    }

    /// `queue/<repo>/<name>` as `key=value` lines.
    pub fn queue_kv<E: Host>(
        e: &E,
        repo: &str,
        name: &str,
    ) -> Option<std::collections::BTreeMap<String, String>> {
        let text = std::fs::read_to_string(e.queue_dir().join(repo).join(name)).ok()?;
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
    pub fn observe<E: Host + super::Needs>(
        e: &E,
        _input: &str,
        spec: &EffectSpec,
    ) -> Result<String, String> {
        let ask: super::ObserveIn = serde_json::from_str(&spec.input).unwrap_or_default();
        e.pr_track(super::NAME, ask.tracked);
        let reg = registry()?;
        let mut snap = Snapshot {
            repos: Default::default(),
            world_running: !e.run_dir().join("world.halted").exists(),
            batches_on_store: e.batches_on_store(),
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
            let base_sha = spira_config::git_refs::sha_of(std::path::Path::new(&dir), &landref)
                .unwrap_or_else(|| {
                    git(&dir, &["rev-parse", &landref], Duration::from_secs(10)).unwrap_or_default()
                });
            let sealed_base = queue_kv(e, &name, "batch").and_then(|kv| kv.get("base").cloned());
            snap.repos.insert(
                name.clone(),
                Repo {
                    mode: reg.land(&name),
                    publish_rec,
                    base_sha,
                    sealed_base,
                    ..Repo::default()
                },
            );
        }
        json(&snap)
    }

    /// The forge reads the decider planned: each open batch's pull request and check, and the
    /// check of each standing publish record. Any read that fails fails the whole.
    pub fn forge_read<E: Host>(_: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let ask: super::ForgeAsk = serde_json::from_str(&spec.input)
            .map_err(|e| format!("{}: bad input: {e}", spec.name))?;
        let reg = registry()?;
        let mut answer = super::ForgeAnswer::default();
        for (name, reads) in &ask.repos {
            let dir = root(&reg, name)?;
            let forge = |verb: &str, args: &[&str]| {
                forge_call(&dir, verb, args, None).map(|r| r.stdout().unwrap_or_default())
            };
            let mut said = super::RepoAnswer::default();
            if let Some(super::ForgePlan::Read(plan)) = &reads.batch {
                let (pr_state, status, candidate) = super::read_plan(&forge, plan)?;
                said.pr_state = Some(pr_state);
                said.status = status;
                said.candidate = candidate;
            }
            if let Some((pr, branch)) = &reads.publish {
                said.publish_status = Some(forge("check-status", &[&pr.to_string(), branch])?);
            }
            answer.repos.insert(name.clone(), said);
        }
        json(&answer)
    }

    /// `act`, which moves `refname` of `repo` to `new`, said on `ref/` once it has: a push says
    /// the remote-tracking ref it updates.
    pub fn moving<E: Host>(
        e: &E,
        repo: &str,
        dir: &Path,
        refname: &str,
        new: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<(), String> {
        let old = spira_config::git_refs::sha_of(dir, refname);
        act()?;
        e.refs().moved(repo, refname, old.as_deref(), new);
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

    /// The fast-forward of the land ref to the batch's sealed head; non-fast-forward is refused.
    pub fn push<E: Host>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let reg = registry()?;
        let dir = root(&reg, &s.repo)?;
        let landref = spira_config::repos::landref(&reg, &s.repo)
            .ok_or_else(|| format!("{}: no land ref", s.repo))?;
        match spira_config::repos::ref_remote(&landref, Some(&s.repo)) {
            Some(remote) => {
                let branch = spira_config::repos::ref_branch(&landref);
                moving(
                    e,
                    &s.repo,
                    &dir,
                    &format!("refs/remotes/{remote}/{branch}"),
                    &s.head,
                    || {
                        git(
                            &dir,
                            &["push", &remote, &format!("{}:refs/heads/{branch}", s.head)],
                            Duration::from_secs(55),
                        )
                    },
                )?
            }
            None => {
                git(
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
                    git(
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
    pub fn land<E: Host>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        land_on(
            &queue::real::RealLc {
                bin: None,
                client: Some(lc(e)),
            },
            &step(spec)?,
        )
    }

    /// [`land`] through the given store.
    pub fn land_on(lc: &queue::real::RealLc, s: &Step) -> Result<String, String> {
        if let Err((rc, why)) = lc.land_batch(&s.batch, &s.version.to_string(), ACTOR, &s.head) {
            if !lc
                .batch_state(&s.batch)
                .is_some_and(|(state, _)| state == "LANDED")
            {
                return Err(format!(
                    "spira-lc land refused for {} (rc={rc}): {why}",
                    s.batch
                ));
            }
        }
        Ok("{}".into())
    }

    /// A landed member's bead, closed with the landing's reason (`land_close_reason`).
    pub fn close_bead<E: Host>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let r = lc(e)
            .call_stdin(
                &["close", &s.bead, "--reason-file", "-", "--actor", ACTOR],
                &queue::ops::helpers::land_close_reason(&s.head),
            )
            .map_err(|e| e.to_string())?;
        if r.code != 0 {
            return Err(format!("close {}: {}", s.bead, r.why()));
        }
        Ok("{}".into())
    }

    pub fn pr_close<E: Host>(_: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let dir = root(&registry()?, &s.repo)?;
        let pr = s.pr.ok_or("no PR to close")?.to_string();
        let r = forge_call(&dir, "pr-close", &[&pr], None)?;
        r.ok()
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("pr-close {pr}: {}", r.err.trim()))
    }

    pub fn cancel_runs<E: Host>(_: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let dir = root(&registry()?, &s.repo)?;
        queue::ops::helpers::cancel_branch_runs(&forge()?, &dir, &s.branch, ACTOR)
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("{}: not every run on {} was cancelled", s.repo, s.branch))
    }

    /// The branch's last run, re-run once (`workflow-rerun`); the forge may decide against it.
    pub fn rerun<E: Host>(_: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let dir = root(&registry()?, &s.repo)?;
        let run = forge_call(&dir, "run-id", &[&s.branch], None)?
            .stdout()
            .map(|o| o.trim().to_string())
            .filter(|r| !r.is_empty())
            .ok_or_else(|| format!("no run on {}", s.branch))?;
        let r = forge_call(&dir, "workflow-rerun", &[&run], None)?;
        r.ok()
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("workflow-rerun {run}: {}", r.err.trim()))
    }

    /// The queue's verdict pass on a batcher-owned red, as a unit keyed so `on_ran` matches it.
    pub fn judgement<E: super::Needs>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        queue_leg_with(e, &s.unit, |bin| super::verdict_leg_argv(bin, &s.repo))
    }

    /// `queue <args>`, as a unit: the queue's own verbs this task has no library entry for.
    fn queue_leg<E: super::Needs>(e: &E, key: &str, args: &[&str]) -> Result<String, String> {
        queue_leg_with(e, key, |bin| {
            std::iter::once(bin)
                .chain(args.iter().map(|a| a.to_string()))
                .collect()
        })
    }

    /// [`queue_leg`] with the whole argv built from the binary's path.
    fn queue_leg_with<E: super::Needs>(
        e: &E,
        key: &str,
        argv: impl FnOnce(String) -> Vec<String>,
    ) -> Result<String, String> {
        let bin = spira_config::release_env::tool("queue")?;
        e.start_unit(super::NAME, key, argv(bin), vec![], None)
    }

    pub fn eject<E: super::Needs>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        queue_leg(
            e,
            &format!("eject.{}.{}", s.batch, s.bead),
            &["eject", &s.bead, "--reason", &s.body, &s.repo],
        )
    }

    /// A closed or merged batch PR: the queue's verdict pass reconciles it (`ops/reconcile.rs`).
    pub fn reconcile<E: Host + super::Needs>(
        e: &E,
        _: &str,
        spec: &EffectSpec,
    ) -> Result<String, String> {
        let s = step(spec)?;
        let started = queue_leg(e, &format!("reconcile.{}", s.batch), &["verdict", &s.repo])?;
        if let Err(why) = queue::ops::forge_batch::clear_pending(e.queue_dir(), &s.repo) {
            eprintln!("queue.step.reconcile: {} left in place: {why}", s.repo);
        }
        Ok(started)
    }

    pub fn sweep<E: super::Needs>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        queue_leg(
            e,
            &format!(
                "sweep.{}.{}",
                s.repo,
                s.key.rsplit('/').next().unwrap_or("0")
            ),
            &["batch", "sweep", "--repo", &s.repo],
        )
    }

    /// A bug for the repo's red head, filed over the store's work door.
    pub fn file_bug<E: Host>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let r = lc(e)
            .call_stdin(
                &[
                    "work",
                    "-",
                    "file",
                    &s.subject,
                    "--for",
                    "builder",
                    "--repo",
                    &s.repo,
                    "--body-file",
                    "-",
                    "--actor",
                    ACTOR,
                ],
                &s.body,
            )
            .map_err(|e| e.to_string())?;
        if r.code != 0 {
            return Err(format!("work file {:?}: {}", s.subject, r.why()));
        }
        Ok(r.out.trim().to_string())
    }

    /// Mail to the session mailbox (`SPIRA_MAIL_SESSION_MAILBOX`), in-process.
    pub fn notify<E: Host>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let env = e.mail().ok_or("no mail environment configured")?;
        let mailbox = cfg("SPIRA_MAIL_SESSION_MAILBOX")?;
        let args = mail::cmds::SendArgs {
            mailbox: &mailbox,
            from: Some("queue <queue@spira>"),
            subject: &s.subject,
            kind: "note",
            default: "",
            class: "",
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        };
        let bd = mail::bead::BdCli { conn_retries: 1 };
        let body = format!("## Note\nRepository: {}\n{}\n", s.repo, s.body);
        mail::cmds::send(&bd, env, &args, body).map(|o| o.delivered_path.display().to_string())
    }

    /// `queue/<repo>/<subject>`, written whole.
    pub fn record<E: Host>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        if s.subject.is_empty() || s.subject.contains('/') {
            return Err(format!("record: bad file name {:?}", s.subject));
        }
        let dir = e.queue_dir().join(&s.repo);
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
}

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn batches_on_store(&self) -> bool;
    /// Starts one unit leg of `task`.
    fn start_unit(
        &self,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<std::path::PathBuf>,
    ) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn batches_on_store(&self) -> bool {
        false
    }
    fn start_unit(
        &self,
        _: &str,
        _: &str,
        _: Vec<String>,
        _: Vec<(String, String)>,
        _: Option<std::path::PathBuf>,
    ) -> Result<String, String> {
        unreachable!("no row is run here")
    }
}

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["batches/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files: crate::queue_files::<S>,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::Check, runtime::ForgeKind::PullRequest],
        topics: &[
            task_kernel::topics::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: EFFECTS,
        runners: {
            use edge as x;
            &[
                (OBSERVE, x::observe::<E>),
                (FORGE_READ, x::forge_read::<E>),
                (PUSH, x::push::<E>),
                (LAND, x::land::<E>),
                (CLOSE_BEAD, x::close_bead::<E>),
                (PR_CLOSE, x::pr_close::<E>),
                (CANCEL_RUNS, x::cancel_runs::<E>),
                (RERUN, x::rerun::<E>),
                (JUDGEMENT, x::judgement::<E>),
                (EJECT, x::eject::<E>),
                (RECONCILE, x::reconcile::<E>),
                (SWEEP, x::sweep::<E>),
                (FILE_BUG, x::file_bug::<E>),
                (NOTIFY, x::notify::<E>),
                (RECORD, x::record::<E>),
                (PR_TOPIC, |e, _, s| e.pr_publish(NAME, &s.input)),
            ]
        },
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("queue.step.cancel_runs", runtime::pools::EffectClass::Forge),
    ("queue.step.close_bead", runtime::pools::EffectClass::Store),
    ("queue.step.eject", runtime::pools::EffectClass::Store),
    ("queue.step.file_bug", runtime::pools::EffectClass::Store),
    ("queue.step.forge_read", runtime::pools::EffectClass::Forge),
    ("queue.step.judgement", runtime::pools::EffectClass::Unit),
    ("queue.step.land", runtime::pools::EffectClass::Store),
    ("queue.step.notify", runtime::pools::EffectClass::Store),
    ("queue.step.observe", runtime::pools::EffectClass::Store),
    ("queue.step.pr_close", runtime::pools::EffectClass::Forge),
    ("queue.step.push", runtime::pools::EffectClass::Git),
    ("queue.step.reconcile", runtime::pools::EffectClass::Store),
    ("queue.step.pr_topic", runtime::pools::EffectClass::Host),
    ("queue.step.record", runtime::pools::EffectClass::Host),
    ("queue.step.rerun", runtime::pools::EffectClass::Forge),
    ("queue.step.sweep", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
#[path = "queue_step_tests.rs"]
mod tests;
