//! The readings: each fact is what git, the forge or the broker says now, and the deciding is the
//! row's. A reading the duty rows step on carries why when the world is halted or the remedies lane
//! is stopped, so the row takes no step on it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};

use deciders::reconciler_wire::{
    AncestryAsk, AncestrySeen, BatchSeen, BranchSeen, Fence, HealthSeen, MergesAsk, MergesSeen,
    RepoRuns, Run, Said, StatesSeen, StrandedAsk, StrandedSeen, Verdict,
};
use reconciler::asked::Asked;
use reconciler::{Seams, MAIN_HEALTH_ROWS};
use reconciler_engine::core::RawStatus;
use spira_config::git_refs::Ref;
use spira_otel::metrics::{self, MetricsSink, Point};

/// Everything outside the program a reading or a step goes through.
pub trait Host: Sync {
    /// Why no step may be taken now, if one may not.
    fn held(&self) -> Option<String>;
    /// Each mapped repository and its checkout.
    fn repos(&self) -> Vec<(String, PathBuf)>;
    /// The landing ref of the repository `name`; none when it has none.
    fn landref(&self, name: &str) -> Option<String>;
    /// The repositories with a queue directory.
    fn queued(&self) -> Vec<String>;
    /// `(branch, sha)` of each `spira/` branch; none when the ref files do not say.
    fn spira_branches(&self, repo: &Path) -> Option<Vec<(String, String)>>;
    /// What `name` names in `repo`, read from the ref files.
    fn ref_sha(&self, repo: &Path, name: &str) -> Ref;
    /// git's exit code for `args` in `repo` and the first line it printed; none when it did not run.
    fn git(&self, repo: &Path, args: &[&str]) -> Option<(i32, String)>;
    /// The lowercase `owner/name` the forge knows `repo` by.
    fn forge_slug(&self, repo: &Path) -> Option<String>;
    /// `forge stranded-runners` of `repo`, or why it did not answer.
    fn stranded_runners(&self, repo: &Path) -> Result<String, String>;
    /// The landing ref's fences, as the reconciler judges them.
    fn fences(&self) -> Result<Fences, String>;
    /// Where this program keeps what must outlive its process.
    fn run_dir(&self) -> Result<PathBuf, String>;
    /// The life of the scheduler that started this program.
    fn life(&self) -> String;
    /// Where this program's own readings of itself are pushed.
    fn metrics(&self) -> MetricsSink;
    /// The retained value of each `bead/<id>/state` topic, by topic.
    fn retained(&self) -> Result<BTreeMap<String, Vec<u8>>, String>;
    /// Runs one step's program; the error names it and how it failed.
    fn run(&self, program: &str, args: &[&str]) -> Result<(), String>;
    fn seams(&self) -> Result<Seams, String>;
    /// Answers kept between messages, keyed by the shas that decide them.
    fn memo(&self) -> &Mutex<reconciler::Memo>;
}

/// The fences' checks by key, and since when the landing ref has been ahead of the active release.
pub struct Fences {
    pub checks: Vec<(String, RawStatus)>,
    pub ahead_since: Option<u64>,
}

/// The unix time a row last gave a judged answer, labelled by `row`.
pub const ANSWERED_AT: &str = "spira_main_health_answered_at";
/// The unix time a row was first asked and owed a judged answer since the scheduler started, kept
/// until one comes; labelled by `row`.
pub const ASKED_SINCE: &str = "spira_main_health_asked_since";
/// The unix time a row was last found to owe no answer, labelled by `row`.
pub const WAIVED_AT: &str = "spira_main_health_waived_at";
/// The unix time the landing ref has been ahead of the active release since, 0 when it is not.
pub const AHEAD_SINCE: &str = "spira_main_ahead_of_release_since";

/// A row judged when its fence passed or failed. While the ref leads the release the lint fence is
/// not run, whatever stands in for it.
fn judged(row: &str, raw: &RawStatus, ahead_since: Option<u64>) -> bool {
    let lint_not_run = row == "lint" && ahead_since.is_some_and(|since| since > 0);
    matches!(raw, RawStatus::Satisfied | RawStatus::Gap { .. }) && !lint_not_run
}

/// The answer for `key`, asked only when none is held; a key-less question is always asked.
fn remembered(
    host: &dyn Host,
    key: Option<String>,
    ask: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    let Some(key) = key else { return ask() };
    let memo = || host.memo().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(held) = memo().get(&key) {
        return Some(held == "true");
    }
    let answer = ask()?;
    memo().insert(key, answer.to_string());
    Some(answer)
}

fn sha(host: &dyn Host, repo: &Path, name: &str) -> Option<String> {
    match host.ref_sha(repo, name) {
        Ref::Sha(s) => Some(s),
        _ => None,
    }
}

fn root(host: &dyn Host, name: &str) -> Option<PathBuf> {
    host.repos()
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, p)| p)
}

/// Whether each GREEN batch's head is on its repository's landing ref.
pub fn ancestry(host: &dyn Host, ask: AncestryAsk) -> AncestrySeen {
    let mut seen = AncestrySeen {
        held: host.held(),
        unread: ask.unread,
        batches: vec![],
    };
    if seen.held.is_some() || seen.unread.is_some() {
        return seen;
    }
    for batch in ask.batches {
        let Some(repo) = root(host, &batch.repo) else {
            continue;
        };
        let Some(landref) = host.landref(&batch.repo).filter(|l| !l.is_empty()) else {
            continue;
        };
        let key = sha(host, &repo, &landref)
            .map(|l| format!("anc:{}:{}:{l}", repo.display(), batch.head));
        let on_ref = remembered(host, key, || {
            match host
                .git(
                    &repo,
                    &["merge-base", "--is-ancestor", &batch.head, &landref],
                )?
                .0
            {
                0 => Some(true),
                1 => Some(false),
                _ => None,
            }
        });
        seen.batches.push(BatchSeen {
            batch,
            landref,
            on_ref,
        });
    }
    seen
}

/// Whether each CERTIFIED bead's `spira/<id>` branch in a queued repository merges onto its base.
pub fn merges(host: &dyn Host, ask: &MergesAsk) -> MergesSeen {
    let mut seen = MergesSeen {
        held: host.held(),
        branches: vec![],
    };
    if seen.held.is_some() {
        return seen;
    }
    for name in host.queued() {
        let Some(repo) = root(host, &name) else {
            continue;
        };
        let Some(base) = host.landref(&name).filter(|l| !l.is_empty()) else {
            continue;
        };
        let Some(branches) = host.spira_branches(&repo) else {
            eprintln!(
                "source-reconciler: the ref files of {} do not say its branches; read as none",
                repo.display()
            ); // loop-safe: no event loop here
            continue;
        };
        for (branch, _) in branches {
            let Some(id) = branch
                .strip_prefix("spira/")
                .filter(|id| ask.certified.contains(*id))
            else {
                continue;
            };
            let key = sha(host, &repo, &base)
                .zip(sha(host, &repo, &format!("refs/heads/{branch}")))
                .map(|(b, t)| format!("merge:{}:{b}:{t}", repo.display()));
            let attr = format!("attr.tree={base}");
            let mergeable = remembered(host, key, || {
                let (code, first) = host.git(
                    &repo,
                    &[
                        "-c",
                        &attr,
                        "merge-tree",
                        "--write-tree",
                        "--no-messages",
                        &base,
                        &branch,
                    ],
                )?;
                let tree = first.len() >= 40 && first.bytes().all(|b| b.is_ascii_hexdigit());
                match code {
                    0 if tree => Some(true),
                    1 if tree => Some(false),
                    _ => None,
                }
            });
            seen.branches.push(BranchSeen {
                repo: name.clone(),
                id: id.to_string(),
                base: base.clone(),
                mergeable,
            });
        }
    }
    seen
}

/// The `STRANDED` lines `forge stranded-runners` prints, one run each.
fn stranded_runs(out: &str) -> Vec<Run> {
    let mut runs: Vec<Run> = vec![];
    for line in out.lines().filter(|l| l.starts_with("STRANDED ")) {
        let field = |name: &str| {
            line.split_whitespace()
                .find_map(|w| w.strip_prefix(name))
                .unwrap_or_default()
                .to_string()
        };
        let run = field("run=");
        if run.is_empty() || runs.iter().any(|r| r.run == run) {
            continue;
        }
        let job = line
            .split_once("job=\"")
            .and_then(|(_, rest)| rest.split_once("\" label="))
            .map(|(j, _)| j.to_string())
            .unwrap_or_default();
        runs.push(Run {
            run,
            job,
            label: field("label="),
            queued: field("queued="),
            runner: field("runner="),
        });
    }
    runs
}

/// The stranded runs of each mapped repository whose queued-job deadline has fallen due.
pub fn stranded(host: &dyn Host, ask: &StrandedAsk) -> StrandedSeen {
    let mut seen = StrandedSeen {
        held: host.held(),
        repos: vec![],
    };
    if seen.held.is_some() {
        return seen;
    }
    let mut repos = host.repos();
    repos.sort();
    repos.dedup_by(|a, b| a.0 == b.0);
    for (name, path) in repos {
        if !host
            .forge_slug(&path)
            .is_some_and(|s| ask.repos.contains(&s))
        {
            continue;
        }
        seen.repos.push(RepoRuns {
            repo: name,
            path: path.to_string_lossy().into_owned(),
            runs: host.stranded_runners(&path).map(|out| stranded_runs(&out)),
        });
    }
    seen
}

fn push_row(sink: &MetricsSink, name: &str, row: &str, at: u64) {
    sink.push(
        &[Point::Gauge {
            name,
            value: at as f64,
        }],
        &[("row", row)],
    );
}

fn asked(host: &dyn Host) -> Option<Asked> {
    match host.run_dir() {
        Ok(run) => Asked::under(run, "main-health", host.life()),
        Err(e) => {
            eprintln!("source-reconciler: first asks are not kept: {e}"); // loop-safe: no event loop here
            None
        }
    }
}

/// A new scheduler life has asked nothing yet, so until it does no row owes an answer. A program
/// started again within a life says nothing.
pub fn announce(host: &dyn Host, now_secs: u64) {
    let Some(asked) = asked(host) else {
        return;
    };
    let sink = host.metrics();
    for row in MAIN_HEALTH_ROWS {
        if asked.begin(row, true) {
            push_row(&sink, WAIVED_AT, row, now_secs);
        }
    }
}

/// The landing ref's fences, pushing since when each row has owed an answer or that it owes none,
/// when each last answered, and since when the ref has led the release.
pub fn health(host: &dyn Host, now_secs: u64) -> Result<HealthSeen, String> {
    let sink = host.metrics();
    let asked = asked(host);
    if let Some(held) = host.held() {
        for row in MAIN_HEALTH_ROWS {
            if let Some(asked) = &asked {
                asked.settle(row);
            }
            push_row(&sink, WAIVED_AT, row, now_secs);
        }
        return Ok(HealthSeen {
            held: Some(held),
            fences: vec![],
        });
    }
    // Before the fences: a run killed at its deadline has still asked.
    if let Some(asked) = &asked {
        for row in MAIN_HEALTH_ROWS {
            if let Some(since) = asked.ask(row, now_secs) {
                push_row(&sink, ASKED_SINCE, row, since);
            }
        }
    }
    let observed = host.fences()?;
    for (key, raw) in &observed.checks {
        if let Some(row) = key
            .strip_prefix("main-health:")
            .filter(|row| judged(row, raw, observed.ahead_since))
        {
            push_row(&sink, ANSWERED_AT, row, now_secs);
            if let Some(asked) = &asked {
                asked.settle(row);
            }
        }
    }
    // The activation alert owns this wait.
    if observed.ahead_since.is_some_and(|since| since > 0) {
        if let Some(asked) = &asked {
            asked.settle("lint");
        }
        push_row(&sink, WAIVED_AT, "lint", now_secs);
    }
    if let Some(since) = observed.ahead_since {
        sink.push(
            &[Point::Gauge {
                name: AHEAD_SINCE,
                value: since as f64,
            }],
            &[],
        );
    }
    let fences = observed
        .checks
        .into_iter()
        .map(|(key, raw)| Fence {
            key,
            verdict: match raw {
                RawStatus::Satisfied => Verdict::Passes,
                RawStatus::Gap { observed, .. } => Verdict::Red(observed),
                RawStatus::Deliberate { reason } => Verdict::Deliberate(reason),
                RawStatus::Unobservable { reason } => Verdict::Unobservable(reason),
            },
        })
        .collect();
    Ok(HealthSeen { held: None, fences })
}

/// Every retained bead state the broker holds.
pub fn states(host: &dyn Host) -> Result<StatesSeen, String> {
    let states = host
        .retained()?
        .iter()
        .filter_map(|(topic, payload)| {
            let id = spira_pub::topics::bead_of_state(topic)?;
            let v: serde_json::Value = serde_json::from_slice(payload).ok()?;
            Some((
                id.to_string(),
                Said {
                    state: v["state"].as_str()?.to_string(),
                    at: v["at"].as_i64(),
                },
            ))
        })
        .collect();
    Ok(StatesSeen { states })
}

/// The host the program runs on.
#[derive(Default)]
pub struct Real {
    /// Answers kept across messages, the fences' reads among them.
    memo: std::sync::Arc<Mutex<reconciler::Memo>>,
    retained: OnceLock<Result<spira_pub::Retained, String>>,
}

impl Real {
    fn home(&self) -> Result<PathBuf, String> {
        spira_config::resolve::locate_home_for_process()
    }

    fn registry(&self) -> Option<spira_config::repos::Registry> {
        Some(spira_config::repos::Registry::from_env(
            BTreeMap::new(),
            &self.home().ok()?,
        ))
    }
}

impl Host for Real {
    fn held(&self) -> Option<String> {
        match spira_config::resolve::run_dir_for_process() {
            Ok(run) => reconciler::held_in(&run),
            Err(e) => Some(format!("reconciler: refused — {e}")),
        }
    }

    fn repos(&self) -> Vec<(String, PathBuf)> {
        let Some(reg) = self.registry() else {
            return vec![];
        };
        reg.names()
            .into_iter()
            .filter_map(|n| Some((n.clone(), PathBuf::from(reg.root(&n)?))))
            .collect()
    }

    fn landref(&self, name: &str) -> Option<String> {
        spira_config::repos::landref(&self.registry()?, name)
    }

    fn queued(&self) -> Vec<String> {
        let Ok(dir) = spira_config::process::cfg("SPIRA_QUEUE_DIR") else {
            return vec![];
        };
        let mut out: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .collect();
        out.sort();
        out
    }

    fn spira_branches(&self, repo: &Path) -> Option<Vec<(String, String)>> {
        spira_config::git_refs::branch_tips(repo, "refs/heads/spira/")
    }

    fn ref_sha(&self, repo: &Path, name: &str) -> Ref {
        spira_config::git_refs::read_ref_in(repo, name)
    }

    fn git(&self, repo: &Path, args: &[&str]) -> Option<(i32, String)> {
        let git = self.seams().ok()?.git;
        let out = spira_config::bounded::bounded(&git)
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let first = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        Some((out.status.code()?, first))
    }

    fn forge_slug(&self, repo: &Path) -> Option<String> {
        spira_config::git_refs::forge_slug_of_checkout(repo).map(|s| s.to_ascii_lowercase())
    }

    fn stranded_runners(&self, repo: &Path) -> Result<String, String> {
        reconciler::run_cmd_stdout(
            &self.seams()?.forge,
            &["stranded-runners", &repo.to_string_lossy()],
        )
    }

    fn fences(&self) -> Result<Fences, String> {
        let cfg = reconciler::Config::from_process(self.seams()?)?.with_memo(self.memo.clone());
        let seen = reconciler::observe_main_health_since(&cfg);
        Ok(Fences {
            checks: seen.checks.into_iter().map(|c| (c.key, c.raw)).collect(),
            ahead_since: seen.ahead_since,
        })
    }

    fn run_dir(&self) -> Result<PathBuf, String> {
        spira_config::resolve::run_dir_for_process()
    }

    fn life(&self) -> String {
        // Run by hand, with no scheduler to name one, a process is its own life.
        std::env::var(runtime::programs::LIFE_ENV)
            .unwrap_or_else(|_| format!("hand-{}", std::process::id()))
    }

    fn metrics(&self) -> MetricsSink {
        metrics::sink_for(
            spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
                .ok()
                .as_deref(),
            crate::NAME,
        )
    }

    fn retained(&self) -> Result<BTreeMap<String, Vec<u8>>, String> {
        let mut wait = std::time::Duration::ZERO;
        let mirror = self.retained.get_or_init(|| {
            wait = spira_pub::CONNECT_DEADLINE;
            spira_pub::Retained::configured(
                spira_pub::topics::BEAD_STATES,
                "source-reconciler-states",
                &spira_config::process::cfg,
            )
        });
        mirror.as_ref().map_err(String::clone)?.values(wait)
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
        reconciler::run_remedy_step(program, args)
    }

    fn seams(&self) -> Result<Seams, String> {
        Seams::production()
    }

    fn memo(&self) -> &Mutex<reconciler::Memo> {
        &self.memo
    }
}

#[cfg(test)]
mod tests {
    use deciders::reconciler_wire::Batch;

    use super::*;
    use crate::fake::Fake;

    fn batch(id: &str, repo: &str) -> Batch {
        Batch {
            id: id.into(),
            repo: repo.into(),
            version: "1".into(),
            head: format!("{id}-head"),
        }
    }

    #[test_id(ty95b03)]
    #[test]
    fn a_batch_head_git_calls_an_ancestor_of_the_landing_ref_is_on_it_and_one_it_does_not_is_not() {
        let host = Fake::mapped(&["r"]);
        host.answer("merge-base --is-ancestor b1-head local/main", 0, "");
        host.answer("merge-base --is-ancestor b2-head local/main", 1, "");
        host.answer("merge-base --is-ancestor b3-head local/main", 128, "");
        let seen = ancestry(
            &host,
            AncestryAsk {
                batches: vec![
                    batch("b1", "r"),
                    batch("b2", "r"),
                    batch("b3", "r"),
                    batch("b4", "unmapped"),
                ],
                unread: None,
            },
        );
        let got: Vec<_> = seen
            .batches
            .iter()
            .map(|b| (b.batch.id.as_str(), b.on_ref))
            .collect();
        assert_eq!(got, [("b1", Some(true)), ("b2", Some(false)), ("b3", None)]);
    }

    #[test_id(tkxpysa)]
    #[test]
    fn an_answer_is_asked_of_git_once_while_the_landing_ref_has_not_moved() {
        let host = Fake::mapped(&["r"]);
        host.answer("merge-base --is-ancestor b1-head local/main", 0, "");
        host.shas
            .lock()
            .unwrap()
            .insert("local/main".into(), "aaa".into());
        let ask = || AncestryAsk {
            batches: vec![batch("b1", "r")],
            unread: None,
        };
        ancestry(&host, ask());
        ancestry(&host, ask());
        assert_eq!(host.git_calls(), 1);
        host.shas
            .lock()
            .unwrap()
            .insert("local/main".into(), "bbb".into());
        ancestry(&host, ask());
        assert_eq!(host.git_calls(), 2);
    }

    #[test_id(trag4tt)]
    #[test]
    fn a_held_world_or_an_unread_list_reads_no_batch() {
        let mut host = Fake::mapped(&["r"]);
        let ask = AncestryAsk {
            batches: vec![batch("b1", "r")],
            unread: Some("unreadable".into()),
        };
        assert!(ancestry(&host, ask).batches.is_empty());
        host.held = Some("halted".into());
        let ask = AncestryAsk {
            batches: vec![batch("b1", "r")],
            unread: None,
        };
        let seen = ancestry(&host, ask);
        assert_eq!(seen.held.as_deref(), Some("halted"));
        assert_eq!(host.git_calls(), 0);
    }

    #[test_id(t461oag)]
    #[test]
    fn only_certified_spira_branches_of_a_queued_repository_are_tried_against_its_base() {
        let host = Fake::mapped(&["r"]);
        *host.queued.lock().unwrap() = vec!["r".into()];
        *host.branches.lock().unwrap() = Some(vec![
            ("spira/sp-a".into(), "1".into()),
            ("spira/sp-b".into(), "2".into()),
            ("spira/sp-c".into(), "3".into()),
        ]);
        let tree = "a".repeat(40);
        host.answer(
            "-c attr.tree=local/main merge-tree --write-tree --no-messages local/main spira/sp-a",
            0,
            &tree,
        );
        host.answer(
            "-c attr.tree=local/main merge-tree --write-tree --no-messages local/main spira/sp-b",
            1,
            &tree,
        );
        let ask = MergesAsk {
            certified: ["sp-a".to_string(), "sp-b".to_string()].into(),
        };
        let got: Vec<_> = merges(&host, &ask)
            .branches
            .iter()
            .map(|b| (b.id.clone(), b.mergeable))
            .collect();
        assert_eq!(
            got,
            [
                ("sp-a".to_string(), Some(true)),
                ("sp-b".to_string(), Some(false))
            ]
        );
    }

    #[test_id(tayhdy1)]
    #[test]
    fn only_a_repository_whose_deadline_is_due_is_read_for_stranded_runs() {
        let host = Fake::mapped(&["r", "s"]);
        host.stranded.lock().unwrap().insert(
            "r".into(),
            Ok("STRANDED run=11 job=\"build x\" label=vm-1 queued=700s runner=gone vmid=3\nnoise\n".into()),
        );
        let ask = StrandedAsk {
            repos: ["o/r".to_string()].into(),
        };
        let seen = stranded(&host, &ask);
        assert_eq!(seen.repos.len(), 1);
        let runs = seen.repos[0].runs.as_ref().unwrap();
        assert_eq!(
            runs,
            &[Run {
                run: "11".into(),
                job: "build x".into(),
                label: "vm-1".into(),
                queued: "700s".into(),
                runner: "gone".into(),
            }]
        );
    }

    #[test_id(tqdd7yv)]
    #[test]
    fn a_forge_listing_that_did_not_answer_is_carried_as_why() {
        let host = Fake::mapped(&["r"]);
        host.stranded
            .lock()
            .unwrap()
            .insert("r".into(), Err("cut short".into()));
        let seen = stranded(
            &host,
            &StrandedAsk {
                repos: ["o/r".to_string()].into(),
            },
        );
        assert_eq!(seen.repos[0].runs, Err("cut short".to_string()));
    }

    #[test_id(t0jrqv4)]
    #[test]
    fn each_fence_verdict_is_carried_and_none_is_run_while_the_world_is_halted() {
        let mut host = Fake::default();
        *host.fences.lock().unwrap() = vec![
            (
                "main-health:lint".into(),
                RawStatus::Gap {
                    desired: String::new(),
                    observed: "red".into(),
                    since_hint: None,
                },
            ),
            ("main-health:lifecycle-guard".into(), RawStatus::Satisfied),
        ];
        let seen = health(&host, 7).unwrap();
        assert_eq!(seen.fences[0].verdict, Verdict::Red("red".into()));
        assert_eq!(seen.fences[1].verdict, Verdict::Passes);
        host.held = Some("halted".into());
        assert!(health(&host, 7).unwrap().fences.is_empty());
    }

    #[test_id(t0zb8em)]
    #[test]
    fn each_retained_bead_state_is_read_by_its_bead_and_another_topic_is_not() {
        let host = Fake::default();
        *host.retained.lock().unwrap() = [
            (
                "bead/sp-a/state".to_string(),
                br#"{"state":"WORKING","at":5}"#.to_vec(),
            ),
            (
                "bead/sp-b/other".to_string(),
                br#"{"state":"READY"}"#.to_vec(),
            ),
            ("bead/sp-c/state".to_string(), b"junk".to_vec()),
        ]
        .into();
        let seen = states(&host).unwrap();
        assert_eq!(
            seen.states,
            [(
                "sp-a".to_string(),
                Said {
                    state: "WORKING".into(),
                    at: Some(5)
                }
            )]
            .into()
        );
    }
}
