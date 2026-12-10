//! `publish`'s row: the decision is the `publish` decider's, called on the decider contract; here
//! are the runners that read the registry, git, files and forge for it and make the pushes,
//! pull-request calls, records and mail it asks for.

use std::collections::BTreeMap;

use decider::Decider;
pub use deciders::publish::*;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, with the store reads it declares made by the scheduler.
pub fn registration(pinned: BTreeMap<String, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "publish.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, Config::new(pinned), wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("publish/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "repos",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "asked",
        drop: &[],
    },
];

/// The runners: git as a child through the Proc port, forge verbs through `forge::client`, the
/// record in the queue directory, mail in-process; the shared plumbing is queue.step's.
pub mod edge {
    use std::collections::BTreeMap;
    use std::time::Duration;

    pub use super::Settled;
    use super::{
        Created, Looked, ObserveIn, Observed, Pr, Pub, Push, Pushed, PublishRec, Repo, Snapshot,
        Trail, MERGE, PHASE,
    };
    use crate::queue_step::edge::{forge, forge_call, git, moving, queue_kv, root};
    use crate::{Host, Outside};
    use runtime::event::EffectSpec;

    fn input(spec: &EffectSpec) -> Result<Pub, String> {
        serde_json::from_str(&spec.input).map_err(|e| format!("{}: bad input: {e}", spec.name))
    }

    fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
        serde_json::to_string(v).map_err(|e| e.to_string())
    }

    /// The remote and branch a repo publishes to (`spira_publish_forge`), or why it does not.
    fn target(reg: &spira_config::repos::Registry, repo: &str) -> Result<(String, String), String> {
        spira_config::repos::publish_forge(reg, repo, &BTreeMap::new())
            .ok_or_else(|| format!("{repo} publishes nowhere"))
    }

    /// A record's fields as the probe reads them; `None` for one without a PR number.
    pub fn publish_rec(kv: &BTreeMap<String, String>) -> Option<PublishRec> {
        let n = |k: &str| kv.get(k).and_then(|v| v.parse().ok()).unwrap_or(0);
        Some(PublishRec {
            pr: kv.get("pr")?.trim_start_matches('#').parse().ok()?,
            head: kv.get("head").cloned().unwrap_or_default(),
            branch: kv.get("branch").cloned().unwrap_or_default(),
            rerun: kv.get("rerun").is_some_and(|v| v == "1"),
            alarmed: kv.get("alarmed").is_some_and(|v| v == "1"),
            opened: n("opened"),
            ci_started: n("ci_started"),
            no_run_paged: kv.get("no_run_paged").is_some(),
        })
    }

    /// The probe's word for a `check-status` answer.
    pub fn ci_label(status: &str) -> &'static str {
        match queue::ops::verdict::normalize_status(status.lines().next().unwrap_or("").trim()) {
            "harness_fault" => "untested",
            "green" => "green",
            "red" => "red",
            _ if status.lines().any(|l| l.starts_with("no-run: ")) => "no_run",
            _ => "pending",
        }
    }

    /// Whether the decision can use the forge's open publish PRs: only a publishing,
    /// unstopped repo with a record, or with a head the forge lacks, reads them.
    pub fn asks_open_prs(
        has_target: bool,
        stopped: bool,
        has_record: bool,
        at_forge: bool,
    ) -> bool {
        has_target && !stopped && (has_record || !at_forge)
    }

    /// What the forge last answered about one repo, and the local head and record it was asked for.
    #[derive(Clone, Debug, Default)]
    pub struct Seen {
        head_sha: String,
        rec_pr: Option<u64>,
        forge_sha: Option<String>,
        fetch_error: Option<String>,
        trail: Option<Result<Trail, String>>,
        diverged: Option<bool>,
        pr: Pr,
        pr_word: String,
        open_publish_prs: Vec<u64>,
        unanswered: bool,
        /// A stopped lane's read skips the open PRs, so it does not serve the lane once released.
        stopped: bool,
    }

    /// The last read of each repo, in this process only: a restart reads again.
    pub type Kept = std::sync::Mutex<BTreeMap<String, Seen>>;

    /// The publish task's fetch of one branch of a forge remote.
    pub fn fetch_forge(
        (refs, name): (&spira_pub::refs::RefBus, &str),
        dir: &std::path::Path,
        remote: &str,
        branch: &str,
        deadline: Duration,
    ) -> Result<String, String> {
        crate::queue_step::edge::fetching(refs, name, dir, &format!("{remote}/{branch}"), || {
            git(dir, &["fetch", "--quiet", remote, branch], deadline)
        })
    }

    /// How far the tracking ref, the last forge tip read, trails the land ref.
    fn trail(
        dir: &std::path::Path,
        landref: &str,
        (remote, branch): &(String, String),
    ) -> Result<Trail, String> {
        crate::unpublished::measure_repo(
            std::path::Path::new("git"),
            dir,
            landref,
            remote,
            branch,
            spira_config::vtime::now_epoch(),
        )
        .map(|m| Trail {
            count: m.count,
            oldest_arrival: m.oldest_arrival,
        })
    }

    /// The remote half of the probe: the fetch of the forge branch and the forge's PRs.
    fn read(
        (refs, name): (&spira_pub::refs::RefBus, &str),
        dir: &std::path::Path,
        target: Option<&(String, String)>,
        (landref, head_sha): (&str, &str),
        at_forge: bool,
        stopped: bool,
        rec: Option<&PublishRec>,
    ) -> Result<Seen, String> {
        let forged = target.map(|(remote, branch)| {
            if at_forge {
                return Ok(head_sha.to_string());
            }
            fetch_forge((refs, name), dir, remote, branch, Duration::from_secs(30))?;
            git(
                dir,
                &["rev-parse", &format!("{remote}/{branch}")],
                Duration::from_secs(10),
            )
        });
        let (forge_sha, fetch_error) = match forged {
            Some(Ok(sha)) => (Some(sha), None),
            Some(Err(why)) => (None, Some(why)),
            None => (None, None),
        };
        let trail = target
            .filter(|_| fetch_error.is_some())
            .map(|t| trail(dir, landref, t));
        let diverged = forge_sha.as_ref().map(|f| {
            !at_forge
                && git(
                    dir,
                    &["merge-base", "--is-ancestor", f, head_sha],
                    Duration::from_secs(10),
                )
                .is_err()
        });
        let (mut pr_word, mut unanswered) = (String::new(), false);
        let mut answer = |reply: forge::client::Reply| {
            let out = reply.stdout();
            unanswered |= out.is_none();
            out
        };
        let pr = match rec {
            None => Pr::Unknown,
            Some(rec) => {
                let n = rec.pr.to_string();
                match answer(forge_call(dir, "pr-state", &[&n], None)?)
                    .map(|s| s.trim().to_ascii_uppercase())
                {
                    Some(s) if s == "OPEN" => {
                        let status =
                            answer(forge_call(dir, "check-status", &[&n, &rec.branch], None)?)
                                .unwrap_or_default();
                        let ci = ci_label(&status);
                        Pr::Open {
                            ci: ci.into(),
                            behind: rec.head != head_sha,
                            tries: u32::from(rec.rerun) + u32::from(rec.alarmed),
                            fail: if ci == "red" {
                                queue::ops::verdict::red_suites_csv(&status)
                            } else {
                                String::new()
                            },
                        }
                    }
                    Some(word) => {
                        pr_word = word;
                        Pr::Gone
                    }
                    None => Pr::Unknown,
                }
            }
        };
        let open_publish_prs = if !asks_open_prs(target.is_some(), stopped, rec.is_some(), at_forge)
        {
            Vec::new()
        } else {
            answer(forge_call(dir, "pr-list-open", &[], None)?)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.split_once(' '))
                .filter(|(_, b)| b.starts_with("spira/publish/"))
                .filter_map(|(n, _)| n.trim_start_matches('#').parse().ok())
                .collect()
        };
        Ok(Seen {
            head_sha: head_sha.to_string(),
            rec_pr: rec.map(|r| r.pr),
            forge_sha,
            fetch_error,
            trail,
            diverged,
            pr,
            pr_word,
            open_publish_prs,
            unanswered,
            stopped,
        })
    }

    /// The probe: per `queue.local` repo, its record, its PR on the forge and the two heads. The
    /// forge is asked on `read`, for a land ref that moved and for a repo not read yet; a repo
    /// with nothing new to decide from is left out. The rounds and the effects in flight are facts.
    pub fn observe<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let ask: ObserveIn = serde_json::from_str(&spec.input).unwrap_or_default();
        let wanted = ask.read;
        let kept = || {
            e.publish_kept()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        // Forgotten before anything can fail, so a read that did not finish is asked again.
        if wanted {
            kept().clear();
        }
        let reg = e.registry()?;
        let mut snap = Snapshot {
            world_running: !e.run_dir().join("world.halted").exists(),
            ..Snapshot::default()
        };
        let local: Vec<String> = reg
            .names()
            .into_iter()
            .filter(|n| reg.land(n) == "queue.local")
            .collect();
        let local_names = local.clone();
        for name in local {
            let dir = root(&reg, &name)?;
            let landref = spira_config::repos::landref(&reg, &name).unwrap_or_default();
            let head_sha =
                match spira_config::git_refs::sha_of(std::path::Path::new(&dir), &landref) {
                    Some(sha) => sha,
                    None => e.git(&dir, &["rev-parse", &landref], Duration::from_secs(10))?,
                };
            let target = spira_config::repos::publish_forge(&reg, &name, &BTreeMap::new());
            let publish_mode = match spira_config::repos::publish_mode(&reg, &name) {
                spira_config::PublishMode::Push => "push",
                _ => "pr",
            };
            let at_forge = target.as_ref().is_some_and(|(remote, branch)| {
                crate::unpublished::published(std::path::Path::new(&dir), &landref, remote, branch)
            });
            let publish_rec = queue_kv(e, &name, "publish").as_ref().and_then(publish_rec);
            let stopped =
                spira_config::scoped_stop::stop_for(e.run_dir(), &name, "publish").is_some();
            let last = kept()
                .get(&name)
                .filter(|s| s.head_sha == head_sha && (stopped || !s.stopped))
                .cloned();
            let reused = last.is_some();
            let mut seen = match last {
                // The record moved or the read was acted on: what it said is no longer the forge.
                Some(s)
                    if s.rec_pr != publish_rec.as_ref().map(|r| r.pr)
                        || ask.spent.contains(&name) =>
                {
                    continue
                }
                Some(s) => s,
                None => {
                    let s = read(
                        (e.refs(), &name),
                        std::path::Path::new(&dir),
                        target.as_ref(),
                        (&landref, &head_sha),
                        at_forge,
                        stopped,
                        publish_rec.as_ref(),
                    )?;
                    kept().insert(name.clone(), s.clone());
                    s
                }
            };
            if at_forge {
                (seen.forge_sha, seen.fetch_error, seen.diverged) =
                    (Some(head_sha.clone()), None, Some(false));
            }
            let Seen {
                forge_sha,
                fetch_error,
                trail,
                diverged,
                pr,
                pr_word,
                open_publish_prs,
                unanswered,
                ..
            } = seen;
            let red_marker =
                queue_kv(e, &name, "publish-red").and_then(|kv| kv.get("head").cloned());
            let fix_forward_live = queue_kv(e, &name, "publish-red")
                .and_then(|kv| kv.get("bead").cloned())
                .is_some_and(|bead| {
                    crate::queue_step::edge::lc(e.lc_socket())
                        .answer(&["show", &bead])
                        .ok()
                        .is_some_and(|o| super::fix_forward_live(&o))
                });
            snap.repos.insert(
                name.clone(),
                Repo {
                    mode: "queue.local".into(),
                    publish_mode: publish_mode.into(),
                    remote: target.as_ref().map(|t| t.0.clone()).unwrap_or_default(),
                    forge_branch: target.as_ref().map(|t| t.1.clone()).unwrap_or_default(),
                    unpublished: target.is_none(),
                    stopped,
                    publish_rec,
                    pr,
                    pr_word,
                    open_publish_prs,
                    forge_sha,
                    fetch_error,
                    trail,
                    unfetched: at_forge,
                    head_sha,
                    diverged,
                    red_marker,
                    fix_forward_live,
                    round_holds_hypervisor: false,
                    unanswered,
                    kept: reused,
                    observed_at: spira_config::vtime::now_epoch(),
                    in_flight: None,
                },
            );
        }
        json(&Observed {
            snapshot: snap,
            local: local_names,
        })
    }

    /// The head pushed to a fresh `spira/publish/<stamp>` branch; answers the branch.
    pub fn push_branch<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let reg = e.registry()?;
        let (remote, _) = target(&reg, &p.repo)?;
        let branch = format!("spira/publish/{}", spira_config::vtime::now_epoch());
        let dir = root(&reg, &p.repo)?;
        moving(
            e,
            &p.repo,
            &dir,
            &format!("refs/remotes/{remote}/{branch}"),
            &p.head,
            || {
                e.git(
                    &dir,
                    &["push", &remote, &format!("{}:refs/heads/{branch}", p.head)],
                    Duration::from_secs(55),
                )
            },
        )?;
        json(&Pub { branch, ..p })
    }

    /// `publish_mode = push`: the plan applied through queue's direct publication, under the
    /// queue lock. A plan that has gone stale writes nothing.
    pub fn push_forge<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        use queue::lock::Acquire;
        let p = input(spec)?;
        let reg = e.registry()?;
        let ground = Direct { e, reg: &reg };
        let _held = match queue::lock::try_lock_as(e.queue_dir(), &p.repo, "publish.push_forge") {
            Acquire::Held(g) => g,
            Acquire::Busy => {
                return json(&Pushed {
                    outcome: Push::Busy,
                    why: "another queue operation holds the lock".into(),
                    command: String::new(),
                })
            }
            Acquire::Unopenable => return Err(format!("{}: cannot open the queue lock", p.repo)),
        };
        let plan = queue::direct::Plan {
            repo: p.repo,
            remote: p.remote,
            branch: p.branch,
            expect: p.base,
            head: p.head,
        };
        json(&pushed(queue::direct::apply(&ground, &plan, None)?))
    }

    fn pushed(outcome: queue::direct::Outcome) -> Pushed {
        use queue::direct::{Missing, Outcome};
        let said = |outcome, why: String, command: String| Pushed {
            outcome,
            why,
            command,
        };
        match outcome {
            Outcome::Settled { .. } => said(Push::Settled, String::new(), String::new()),
            Outcome::Dropped(moved) => said(Push::Dropped, moved.to_string(), String::new()),
            Outcome::Held(hold) => said(Push::Held, hold.to_string(), String::new()),
            Outcome::Missing(Missing::Evidence { why, command }) => {
                said(Push::Missing, why, command)
            }
            Outcome::Missing(missing) => said(Push::Missing, missing.to_string(), String::new()),
        }
    }

    /// A git command that failed with nothing on stderr found nothing, as `rev-parse -q` and `grep -l`
    /// do; any other failure is one the caller cannot go on from.
    fn silent_is_none(answer: Result<String, String>) -> Result<Option<String>, String> {
        match answer {
            Err(why) if why.starts_with("git ") && why.trim_end().ends_with(':') => Ok(None),
            answer => answer.map(Some),
        }
    }

    /// The landing runners' host, as the direct publication reads and writes it.
    struct Direct<'a, E> {
        e: &'a E,
        reg: &'a spira_config::repos::Registry,
    }

    impl<E: Outside> Direct<'_, E> {
        fn git(&self, dir: &std::path::Path, args: &[&str]) -> Result<String, String> {
            self.e.git(dir, args, Duration::from_secs(5))
        }
    }

    impl<E: Outside> queue::direct::Ground for Direct<'_, E> {
        fn run_dir(&self) -> &std::path::Path {
            self.e.run_dir()
        }
        fn queue_dir(&self) -> &std::path::Path {
            self.e.queue_dir()
        }
        fn verdicts_dir(&self) -> std::path::PathBuf {
            queue::direct::process_verdicts_dir(self.e.run_dir())
        }
        fn now(&self) -> u64 {
            spira_config::vtime::now_epoch()
        }
        fn target(&self, repo: &str) -> Result<queue::direct::Target, String> {
            let forge = spira_config::repos::publish_forge(self.reg, repo, &BTreeMap::new());
            Ok(queue::direct::Target {
                dir: root(self.reg, repo)?,
                unpublished: forge.is_none(),
                remote: forge.clone().map(|f| f.0).unwrap_or_default(),
                branch: forge.map(|f| f.1).unwrap_or_default(),
                push_mode: spira_config::repos::publish_mode(self.reg, repo)
                    == spira_config::PublishMode::Push,
                landref: spira_config::repos::landref(self.reg, repo),
            })
        }
        fn rev(&self, dir: &std::path::Path, rev: &str) -> Result<Option<String>, String> {
            silent_is_none(self.git(dir, &["rev-parse", "--verify", "-q", rev]))
        }
        fn ancestor(&self, dir: &std::path::Path, a: &str, b: &str) -> Result<bool, String> {
            self.git(dir, &["rev-list", "-n", "1", a, &format!("^{b}")])
                .map(|left| left.is_empty())
        }
        fn log_range(
            &self,
            dir: &std::path::Path,
            range: &str,
        ) -> Result<Vec<queue::model::RangeCommit>, String> {
            self.git(dir, &["log", "-z", "--format=%H%x1f%P%x1f%s", range])
                .map(|log| queue::publish_range::parse_log(&log))
        }
        fn remote_tip(
            &self,
            dir: &std::path::Path,
            remote: &str,
            branch: &str,
        ) -> Result<Option<String>, String> {
            // batch-job: a network read of the remote, bounded by the request's own deadline
            self.e
                .git(
                    dir,
                    &["ls-remote", remote, &format!("refs/heads/{branch}")],
                    Duration::from_secs(30),
                )
                .map(|out| out.split_whitespace().next().map(str::to_string))
        }
        fn fetch(&self, dir: &std::path::Path, remote: &str, branch: &str) -> Result<(), String> {
            fetch_forge(
                (self.e.refs(), ""),
                dir,
                remote,
                branch,
                Duration::from_secs(30),
            )
            .map(|_| ())
        }
        fn push_leased(
            &self,
            dir: &std::path::Path,
            plan: &queue::direct::Plan,
        ) -> Result<(), String> {
            let (remote, branch) = (&plan.remote, &plan.branch);
            moving(
                self.e,
                &plan.repo,
                dir,
                &format!("refs/remotes/{remote}/{branch}"),
                &plan.head,
                || {
                    self.e.git(
                        dir,
                        &[
                            "push",
                            &format!("--force-with-lease=refs/heads/{branch}:{}", plan.expect),
                            remote,
                            &format!("{}:refs/heads/{branch}", plan.head),
                        ],
                        Duration::from_secs(55),
                    )
                },
            )
        }
        fn members(&self, dir: &std::path::Path, expect: &str, head: &str) -> Result<usize, String> {
            range_members(self.e, dir, expect, head).map(|m| m.len())
        }
        fn fix_forward_live(&self, bead: &str) -> bool {
            crate::queue_step::edge::lc(self.e.lc_socket())
                .answer(&["show", bead])
                .ok()
                .is_some_and(|o| super::fix_forward_live(&o))
        }
        fn grep_files(
            &self,
            dir: &std::path::Path,
            rev: &str,
            needle: &str,
            glob: &str,
        ) -> Result<Vec<String>, String> {
            silent_is_none(self.git(
                dir,
                &[
                    "grep",
                    "-l",
                    "-F",
                    "-e",
                    needle,
                    rev,
                    "--",
                    &format!(":(glob){glob}"),
                ],
            ))
            .map(|out| {
                out.unwrap_or_default()
                    .lines()
                    .filter_map(|l| l.strip_prefix(&format!("{rev}:")).map(String::from))
                    .collect()
            })
        }
        fn read_at(
            &self,
            dir: &std::path::Path,
            rev: &str,
            path: &str,
        ) -> Result<Option<String>, String> {
            match self.git(dir, &["show", &format!("{rev}:{path}")]) {
                Err(why) if why.contains("does not exist") || why.contains("exists on disk") => {
                    Ok(None)
                }
                shown => shown.map(Some),
            }
        }
        fn deny_snapshot(&self, at: u64) -> Result<String, String> {
            queue::real::deny_list_snapshot(at)
        }
        fn variable_set(
            &self,
            dir: &std::path::Path,
            name: &str,
            value: &str,
        ) -> Result<(), String> {
            let r = self.e.forge(dir, "variable-set", &[name], Some(value.as_bytes()))?;
            r.ok()
                .then_some(())
                .ok_or_else(|| format!("variable-set {name}: {}", r.err.trim()))
        }
    }

    /// The publish PR from the pushed branch onto the forge branch, preflighted.
    pub fn pr_create<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let reg = e.registry()?;
        let dir = root(&reg, &p.repo)?;
        let (_, forge_branch) = target(&reg, &p.repo)?;
        let pre = e.forge(&dir, "pr-preflight", &[&p.branch], None)?;
        if !pre.ok() {
            return Err(format!("pr-preflight {}: {}", p.branch, pre.err.trim()));
        }
        let range = if p.base.is_empty() {
            p.head.clone()
        } else {
            format!("{}..{}", p.base, p.head)
        };
        let subjects = e
            .git(
                &dir,
                &["log", "--format=%s", &range],
                Duration::from_secs(10),
            )
            .unwrap_or_default();
        let body = format!("Publish queue: {} landed on the local base since the last publish, for {}.\n\nThese commits already fast-forwarded the base locally; CI here is confirmation, not the gate. A red run files a fix-forward bead — it never rolls back production.\n\n{}", p.head, p.repo, subjects.lines().map(|s| format!("- {s}\n")).collect::<String>());
        let title = super::pr_title(&p.head, &p.repo);
        let r = e.forge(
            &dir,
            "pr-create",
            &[&p.branch, &forge_branch, &title],
            Some(body.trim_end().as_bytes()),
        )?;
        if !r.ok() {
            return Err(format!(
                "pr-create {}: rc={}: {}",
                p.branch,
                r.code,
                r.err.trim()
            ));
        }
        let pr = r
            .out
            .trim()
            .trim_start_matches('#')
            .parse()
            .map_err(|_| format!("forge returned no PR number for {}", p.branch))?;
        json(&Created { pr })
    }

    pub fn pr_close<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let r = e.forge(
            &root(&e.registry()?, &p.repo)?,
            "pr-close",
            &[&p.pr.to_string()],
            None,
        )?;
        r.ok()
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("pr-close {}: {}", p.pr, r.err.trim()))
    }

    /// Removes the record only while it still names `p.pr`, under the queue lock: a missing record
    /// or one naming another PR is left alone, so a retry never deletes the next PR's record.
    pub fn retire<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        use queue::lock::Acquire;
        let p = input(spec)?;
        let _held = match queue::lock::try_lock_as(e.queue_dir(), &p.repo, "publish.retire") {
            Acquire::Held(g) => g,
            Acquire::Busy => {
                return Err(format!(
                    "{}: another queue operation holds the lock",
                    p.repo
                ))
            }
            Acquire::Unopenable => return Err(format!("{}: cannot open the queue lock", p.repo)),
        };
        let path = e.queue_dir().join(&p.repo).join("publish");
        let Some(kv) = queue::records::read_kv(&path)? else {
            return Ok("{}".into());
        };
        if kv.get("pr").map(|v| v.trim_start_matches('#')) != Some(p.pr.to_string().as_str()) {
            return Ok("{}".into());
        }
        std::fs::remove_file(&path)
            .map_err(|e| format!("{}: cannot remove the publish record: {e}", p.repo))?;
        queue::ops::landing_log(
            e.run_dir(),
            &format!(
                "QUEUE PUBLISH_SUPERSEDED {} repo={} pr={} action={}",
                spira_config::vtime::now_epoch(),
                p.repo,
                p.pr,
                p.subject
            ),
        );
        Ok("{}".into())
    }

    pub fn cancel_runs<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let dir = root(&e.registry()?, &p.repo)?;
        queue::ops::helpers::cancel_branch_runs(&forge()?, &dir, &p.branch, "publish")
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("{}: not every run on {} was cancelled", p.repo, p.branch))
    }

    /// The publish branch's run, re-run once; the record then says `rerun=1`.
    pub fn rerun<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let dir = root(&e.registry()?, &p.repo)?;
        rerun_with(
            &|verb, args| e.forge(&dir, verb, args, None),
            e.queue_dir(),
            e.run_dir(),
            &p,
        )?;
        Ok("{}".into())
    }

    pub type ForgeCall<'a> = &'a dyn Fn(&str, &[&str]) -> Result<forge::client::Reply, String>;

    /// `rerun` over any forge call: one `landing.log` line for the re-run started, or refused.
    pub fn rerun_with(
        call: ForgeCall,
        queue_dir: &std::path::Path,
        run_dir: &std::path::Path,
        p: &Pub,
    ) -> Result<(), String> {
        let refuse = |run: &str, why: String| {
            queue::ops::landing_log(
                run_dir,
                &format!(
                    "QUEUE PUBLISH_RERUN_REFUSED {} repo={} pr={} run={run} why={why}",
                    spira_config::vtime::now_epoch(),
                    p.repo,
                    p.pr
                ),
            );
            Err(why)
        };
        let run = match call("run-id", &[&p.branch]) {
            Ok(r) => r
                .stdout()
                .map(|o| o.trim().to_string())
                .filter(|r| !r.is_empty()),
            Err(e) => return refuse("none", e.lines().next().unwrap_or("").into()),
        };
        let Some(run) = run else {
            return refuse("none", format!("no run on {}", p.branch));
        };
        let status = call("check-status", &[&p.branch])
            .ok()
            .and_then(|r| r.stdout())
            .unwrap_or_default();
        let field = |key: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let (cause, market) = (
            field("runner-lost: ").unwrap_or_else(|| "untested".into()),
            field("runner-market: ").unwrap_or_else(|| "unknown".into()),
        );
        let r = match call("workflow-rerun", &[&run]) {
            Ok(r) => r,
            Err(e) => return refuse(&run, e.lines().next().unwrap_or("").into()),
        };
        if !r.ok() {
            let first = r.err.lines().next().unwrap_or("").trim();
            return refuse(&run, format!("code={} {first}", r.code));
        }
        queue::ops::landing_log(
            run_dir,
            &format!(
                "QUEUE PUBLISH_RERUN {} repo={} pr={} run={run} cause={cause} market={market}",
                spira_config::vtime::now_epoch(),
                p.repo,
                p.pr
            ),
        );
        write_record(queue_dir, p, None, spira_config::vtime::now_epoch())
    }

    /// The publish branch's gate started by dispatch (every suite), once; the record then says `ci_started`.
    pub fn start_ci<E: Outside>(e: &E, k: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let dir = root(&e.registry()?, &p.repo)?;
        let r = e.forge(&dir, "dispatch", &[&p.branch, ""], None)?;
        if !r.ok() {
            return Err(format!("dispatch {}: {}", p.branch, r.err.trim()));
        }
        record(e, k, spec)
    }

    /// `queue/<repo>/publish`: a new PR's record, an adoption, or fields set on the open one.
    /// A whole record carries what queue's `settle_publish` refuses one without (`remote`,
    /// `forge_branch`) and the `members` its red path files the fix-forward for, as
    /// `queue publish` and `queue publish-settle`'s adoption wrote them.
    pub fn record<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let mut p = input(spec)?;
        let fresh = if p.record.is_empty() || p.record.contains_key("adopt") {
            let reg = e.registry()?;
            let dir = root(&reg, &p.repo)?;
            let (remote, forge_branch) = target(&reg, &p.repo)?;
            if p.record.contains_key("adopt") {
                adopted(e.refs(), &dir, &remote, &forge_branch, &mut p)?;
            }
            let members = range_members(e, &dir, &p.base, &p.head)?;
            Some(Fresh {
                remote,
                forge_branch,
                members,
            })
        } else {
            None
        };
        write_record(
            e.queue_dir(),
            &p,
            fresh.as_ref(),
            spira_config::vtime::now_epoch(),
        )?;
        Ok("{}".into())
    }

    /// The adopted PR's branch from the forge's open list, and its head and base as the remote
    /// holds them (`adopt_forge_publish`).
    fn adopted(
        refs: &spira_pub::refs::RefBus,
        dir: &std::path::Path,
        remote: &str,
        forge_branch: &str,
        p: &mut Pub,
    ) -> Result<(), String> {
        let listed = forge_call(dir, "pr-list-open", &[], None)?
            .stdout()
            .unwrap_or_default();
        p.branch = listed
            .lines()
            .filter_map(|l| l.split_once(' '))
            .find(|(n, _)| n.trim_start_matches('#').parse::<u64>() == Ok(p.pr))
            .map(|(_, b)| b.trim().to_string())
            .ok_or_else(|| format!("{}: PR {} is not among the forge's open PRs", p.repo, p.pr))?;
        for b in [p.branch.as_str(), forge_branch] {
            fetch_forge((refs, &p.repo), dir, remote, b, Duration::from_secs(30))?;
        }
        p.head = git(
            dir,
            &["rev-parse", &format!("refs/remotes/{remote}/{}", p.branch)],
            Duration::from_secs(10),
        )?;
        p.base = git(
            dir,
            &[
                "rev-parse",
                &format!("refs/remotes/{remote}/{forge_branch}"),
            ],
            Duration::from_secs(10),
        )?;
        Ok(())
    }

    /// The members of base..head: land commits, and beads the store records LANDED at a tip in
    /// the range (queue's `range_members`).
    fn range_members<E: Outside>(
        e: &E,
        dir: &std::path::Path,
        base: &str,
        head: &str,
    ) -> Result<Vec<queue::model::Member>, String> {
        use queue::ports::Lc as _;
        let range = if base.is_empty() {
            head.to_string()
        } else {
            format!("{base}..{head}")
        };
        let commits = queue::publish_range::parse_log(&git(
            dir,
            &["log", "-z", "--format=%H%x1f%P%x1f%s", &range],
            Duration::from_secs(10),
        )?);
        let lc = queue::real::RealLc {
            bin: None,
            client: Some(crate::queue_step::edge::lc(e.lc_socket())),
        };
        let ok = |args: &[&str]| git(dir, args, Duration::from_secs(10)).is_ok();
        let in_range = |t: &str| {
            queue::ident::check("tip", t).is_ok()
                && ok(&["cat-file", "-e", &format!("{t}^{{commit}}")])
                && ok(&["merge-base", "--is-ancestor", t, head])
                && (base.is_empty() || !ok(&["merge-base", "--is-ancestor", t, base]))
        };
        members_of(&commits, |ids| lc.bead_rows_of(ids), &in_range)
    }

    fn members_of(
        commits: &[queue::model::RangeCommit],
        rows_of: impl Fn(&[String]) -> Result<Vec<queue::model::LcBeadRow>, String>,
        in_range: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<queue::model::Member>, String> {
        let rows = rows_of(&queue::publish_range::candidate_ids(commits))?
            .into_iter()
            .map(|r| (r.bead_id.clone(), r))
            .collect();
        Ok(queue::publish_range::members(commits, &rows, in_range))
    }

    /// What a new record carries beyond the act's input: where it publishes and who is in it.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Fresh {
        pub remote: String,
        pub forge_branch: String,
        pub members: Vec<queue::model::Member>,
    }

    /// The record written under `queue_dir/<repo>/publish`: whole when `p.record` is empty (a
    /// new PR) or names an adoption, from `fresh`; else `p.record`'s fields set on the record
    /// there, the rest kept.
    pub fn write_record(
        queue_dir: &std::path::Path,
        p: &Pub,
        fresh: Option<&Fresh>,
        opened: u64,
    ) -> Result<(), String> {
        let path = queue_dir.join(&p.repo).join("publish");
        let rec = if p.record.is_empty() || p.record.contains_key("adopt") {
            let f = fresh.ok_or_else(|| {
                format!(
                    "{}: a new publish record needs its remote, forge branch and members",
                    p.repo
                )
            })?;
            let mut rec = queue::records::Kv::default();
            for (k, v) in [
                ("pr", p.pr.to_string()),
                ("head", p.head.clone()),
                ("base", p.base.clone()),
                ("members", queue::model::render_members(&f.members)),
                ("opened", opened.to_string()),
                ("branch", p.branch.clone()),
                ("remote", f.remote.clone()),
                ("forge_branch", f.forge_branch.clone()),
            ] {
                rec.push(k, &v);
            }
            rec
        } else {
            let mut rec = queue::records::read_kv(&path)?.unwrap_or_default();
            for (k, v) in &p.record {
                match rec.lines.iter_mut().find(|(f, _)| f == k) {
                    Some(l) => l.1 = v.clone(),
                    None => rec.push(k, v),
                }
            }
            rec
        };
        queue::records::write_atomic(&path, &rec.render())
    }

    fn waits(why: impl Into<String>) -> Result<String, String> {
        json(&Settled {
            settled: false,
            why: why.into(),
            busy: false,
        })
    }

    /// queue's `settle_publish`, green half, under the queue lock. The look reads the record, the
    /// PR's state and its CI; the decider says from them whether to merge. The merge fast-forwards
    /// the forge branch to the record's head, closes the PR and retires the record, and a refused
    /// fast-forward is an error with the record left for a hand look.
    pub fn settle<E: Outside>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
        use queue::lock::Acquire;
        let p = input(spec)?;
        let merging = p.record.get(PHASE).map(String::as_str) == Some(MERGE);
        let _held = match queue::lock::try_lock_as(e.queue_dir(), &p.repo, "publish.settle") {
            Acquire::Held(g) => g,
            Acquire::Busy if merging => {
                return json(&Settled {
                    settled: false,
                    why: "another queue operation holds the lock".into(),
                    busy: true,
                })
            }
            Acquire::Busy => {
                return json(&Looked {
                    busy: true,
                    ..Looked::default()
                })
            }
            Acquire::Unopenable => return Err(format!("{}: cannot open the queue lock", p.repo)),
        };
        if merging {
            merge(e, &p)
        } else {
            look(e, &p)
        }
    }

    fn look<E: Outside>(e: &E, p: &Pub) -> Result<String, String> {
        let record = queue::records::read_kv(&e.queue_dir().join(&p.repo).join("publish"))?;
        let fields: Option<BTreeMap<String, String>> =
            record.as_ref().map(|kv| kv.lines.iter().cloned().collect());
        let mut seen = Looked {
            record: fields,
            ..Looked::default()
        };
        let branch = seen
            .record
            .as_ref()
            .and_then(|r| r.get("branch").cloned())
            .filter(|b| !b.is_empty());
        if let Some(branch) = branch {
            let dir = root(&e.registry()?, &p.repo)?;
            let pr = p.pr.to_string();
            seen.pr_state = e
                .forge(&dir, "pr-state", &[&pr], None)?
                .stdout()
                .unwrap_or_default();
            seen.status = e
                .forge(&dir, "check-status", &[&pr, &branch], None)?
                .stdout()
                .unwrap_or_default();
        }
        json(&seen)
    }

    /// Only the PR and head the look saw: a record that moved since is left alone.
    fn merge<E: Outside>(e: &E, p: &Pub) -> Result<String, String> {
        let qdir = e.queue_dir().join(&p.repo);
        let Some(kv) = queue::records::read_kv(&qdir.join("publish"))? else {
            return waits("no publish record");
        };
        let field = |k: &str| kv.get(k).unwrap_or_default().to_string();
        let (pr, head, remote, forge_branch) = (
            field("pr"),
            field("head"),
            field("remote"),
            field("forge_branch"),
        );
        if pr.trim_start_matches('#') != p.pr.to_string() || head != p.head {
            return waits("the record moved since it was looked at");
        }
        let dir = root(&e.registry()?, &p.repo)?;
        moving(e, &p.repo, &dir, &format!("refs/remotes/{remote}/{forge_branch}"), &head, || e.git(&dir, &["push", &remote, &format!("{head}:refs/heads/{forge_branch}")], Duration::from_secs(55))).map_err(|why| format!("publish PR {pr} green but {remote}/{forge_branch} would not fast-forward to {head}: {why}"))?;
        let closed = e.forge(&dir, "pr-close", &[&pr], None)?;
        for f in ["publish", "publish-red-streak", "publish-fault-retries"] {
            let _ = std::fs::remove_file(qdir.join(f));
        }
        queue::ops::landing_log(
            e.run_dir(),
            &format!(
                "QUEUE PUBLISH_GREEN {} repo={} pr={pr} head={head}",
                spira_config::vtime::now_epoch(),
                p.repo
            ),
        );
        json(&Settled {
            settled: true,
            busy: false,
            why: if closed.ok() {
                String::new()
            } else {
                format!("merged; pr-close {pr}: {}", closed.err.trim())
            },
        })
    }

    pub fn notify<E: Host>(e: &E, k: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let s = crate::queue_step::Step {
            repo: p.repo,
            subject: p.subject,
            body: p.body,
            ..Default::default()
        };
        let spec = EffectSpec::keyed(
            spec.name.clone(),
            spec.key.clone(),
            serde_json::to_string(&s).map_err(|e| e.to_string())?,
            spec.deadline_ms,
        );
        crate::queue_step::edge::notify(e, k, &spec)
    }
}

/// Whether the publish-red fix-forward bead is still live, from `spira-lc show`'s typed row: a
/// row in any terminal state (LANDED, SUPERSEDED, DROPPED, DONE) is not, so the red is filed
/// again; an unreadable answer or no row is not live either.
pub fn fix_forward_live(show_json: &str) -> bool {
    spira_store::lc_state::parse_show(show_json)
        .ok()
        .flatten()
        .is_some_and(|r| !r.terminal())
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["batches/", "lifecycle/", "planning/", "readiness/"],
            looks: &["deliveries/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| MIN_GAP_MS,
        files: crate::queue_files::<S>,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest, runtime::ForgeKind::Push],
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
                (NOTIFY, x::notify::<E>),
                (PR_TOPIC, |e, _, s| e.pr_publish(NAME, &s.input)),
            ]
        },
        keys: &[KEYS],
        wake: |_, w| runtime::Wake { keys: true, ..w },
        build: |s| registration(task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("publish.cancel_runs", runtime::pools::EffectClass::Forge),
    ("publish.pr_topic", runtime::pools::EffectClass::Host),
    ("publish.retire", runtime::pools::EffectClass::Git),
    ("publish.notify", runtime::pools::EffectClass::Store),
    ("publish.observe", runtime::pools::EffectClass::Store),
    ("publish.pr_close", runtime::pools::EffectClass::Forge),
    ("publish.pr_create", runtime::pools::EffectClass::Forge),
    ("publish.push_branch", runtime::pools::EffectClass::Git),
    ("publish.push_forge", runtime::pools::EffectClass::Git),
    ("publish.record", runtime::pools::EffectClass::Host),
    ("publish.rerun", runtime::pools::EffectClass::Forge),
    ("publish.settle", runtime::pools::EffectClass::Git),
    ("publish.start_ci", runtime::pools::EffectClass::Forge),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tpwzbvw)]
    #[test]
    fn a_publish_record_reads_from_its_fields_and_one_without_a_pr_number_is_none() {
        let kv = |p: &[(&str, &str)]| {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let got = edge::publish_rec(&kv(&[
            ("pr", "#12"),
            ("head", "h"),
            ("rerun", "1"),
            ("opened", "30"),
            ("no_run_paged", ""),
        ]));
        let got = got.unwrap();
        assert_eq!(
            (
                got.pr,
                got.head.as_str(),
                got.rerun,
                got.alarmed,
                got.opened
            ),
            (12, "h", true, false, 30)
        );
        assert!(got.no_run_paged);
        assert_eq!(edge::publish_rec(&kv(&[("head", "h")])), None);
        assert_eq!(edge::publish_rec(&kv(&[("pr", "x")])), None);
    }

    #[test_id(tvctc02)]
    #[test]
    fn a_check_status_answer_is_labelled_for_the_probe() {
        assert_eq!(edge::ci_label("green"), "green");
        assert_eq!(edge::ci_label("red\nred-suite: unit"), "red");
        assert_eq!(edge::ci_label("harness_fault"), "untested");
        assert_eq!(edge::ci_label("provision_fault"), "untested");
        assert_eq!(edge::ci_label("pending\nno-run: none yet"), "no_run");
        assert_eq!(edge::ci_label("pending"), "pending");
    }

    #[test_id(twug7vf)]
    #[test]
    fn the_forge_prs_are_asked_for_only_by_a_publishing_unstopped_repo_with_a_record_or_a_head_the_forge_lacks(
    ) {
        assert!(edge::asks_open_prs(true, false, true, true));
        assert!(edge::asks_open_prs(true, false, false, false));
        assert!(!edge::asks_open_prs(true, false, false, true));
        assert!(!edge::asks_open_prs(true, true, true, false));
        assert!(!edge::asks_open_prs(false, false, true, false));
    }

    #[test_id(tvz358a)]
    #[test]
    fn a_fix_forward_bead_that_cannot_be_read_is_not_live() {
        assert!(!fix_forward_live(""));
        assert!(!fix_forward_live("not json"));
    }
}
