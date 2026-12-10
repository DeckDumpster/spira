//! What the sentinel's store and log checks read outside the store: the queue's branches, the lock
//! files and the throttle stamp, the repository holding each certified branch, the slow-query log
//! and the metrics store, the dolt log, and the alarms the intake holds. Each fact is the answer to
//! one message; the reading is data and the deciding is the check's.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use deciders::sentinel_wire::{
    Branch, BranchesAsk, BranchesSeen, Certified, DoltSeen, Drop, Found, HeldSeen, Holder,
    QueueAsk, QueueSeen, SlowAsk, SlowSeen, Spent, Tail,
};
use spira_store::lc_call::{BUDGET_SPENT_SERIES, UNALARMED_MARKS};

/// What the program reads configuration, the environment, the repository map and git through.
pub struct Env<'a> {
    pub cfg: &'a dyn Fn(&str) -> Result<String, String>,
    pub getenv: &'a dyn Fn(&str) -> Option<String>,
    pub repos: &'a dyn Repos,
    pub git: &'a dyn Git,
}

pub trait Repos {
    /// The checkout the repo map names for `name`.
    fn checkout(&self, name: &str) -> Result<String, String>;
    /// Every registered repository's name and root.
    fn roots(&self) -> Result<Vec<(String, String)>, String>;
    fn is_pr(&self, name: &str) -> Result<bool, String>;
    /// The ref `name` lands on.
    fn landref(&self, name: &str) -> Option<String>;
    /// Every registered repository whose work lands by push, with its root.
    fn push_roots(&self) -> Result<Vec<(String, String)>, String>;
}

pub trait Git {
    fn ref_exists(&self, repo: &str, refname: &str) -> bool;
    /// The sha `refname` names in `repo`.
    fn ref_sha(&self, repo: &str, refname: &str) -> Option<String>;
    fn is_ancestor(&self, repo: &str, tip: &str, onto: &str) -> bool;
    /// The bead id of each `spira/<id>` branch the checkout at `root` holds.
    fn spira_branches(&self, root: &str) -> Vec<String>;
}

/// The repo map and git as the harness has them.
pub struct Real;

impl Real {
    fn registry() -> Result<spira_config::repos::Registry, String> {
        watchtower::seams::registry()
    }
}

impl Repos for Real {
    fn checkout(&self, name: &str) -> Result<String, String> {
        watchtower::seams::mapped_checkout(&Real::registry()?, name)
    }

    fn roots(&self) -> Result<Vec<(String, String)>, String> {
        let reg = Real::registry()?;
        Ok(reg
            .all()
            .into_iter()
            .filter_map(|n| reg.root(&n).map(|r| (n, r)))
            .collect())
    }

    fn is_pr(&self, name: &str) -> Result<bool, String> {
        Ok(Real::registry()?.land(name) == "pr")
    }

    fn landref(&self, name: &str) -> Option<String> {
        spira_config::repos::landref(&Real::registry().ok()?, name)
    }

    fn push_roots(&self) -> Result<Vec<(String, String)>, String> {
        let reg = Real::registry()?;
        Ok(reg
            .all()
            .into_iter()
            .filter(|n| reg.land(n) == "push")
            .filter_map(|n| reg.root(&n).map(|r| (n, r)))
            .collect())
    }
}

impl Git for Real {
    fn ref_exists(&self, repo: &str, refname: &str) -> bool {
        watchtower::git::ref_exists(Some(repo), refname)
    }

    fn ref_sha(&self, repo: &str, refname: &str) -> Option<String> {
        watchtower::git::ref_sha(Some(repo), refname)
    }

    fn is_ancestor(&self, repo: &str, tip: &str, onto: &str) -> bool {
        watchtower::git::is_ancestor(Some(repo), tip, onto)
    }

    fn spira_branches(&self, root: &str) -> Vec<String> {
        spira_config::git_refs::spira_tips(Path::new(root))
            .map(|tips| tips.into_keys().collect())
            .unwrap_or_default()
    }
}

fn run_dir(env: &Env) -> Result<PathBuf, String> {
    (env.cfg)("SPIRA_RUN").map(PathBuf::from)
}

fn noted(run: &Path) -> Vec<String> {
    watchtower::incident::noted(run)
}

fn input<T: serde::de::DeserializeOwned>(fact: &str, text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|e| format!("{fact} input: {e}"))
}

fn said(fact: &str, seen: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string(seen).map_err(|e| format!("{fact}: {e}"))
}

/// The queue throttle's stamp file.
pub fn stamp_path(env: &Env, run: &Path) -> PathBuf {
    deciders::sentinel_wire::stamp_path((env.getenv)("SPIRA_THROTTLE_STAMP"), run)
}

/// Whether a certified row's tip is on the land ref: none when the row names no real tip.
fn landed(env: &Env, repo: &str, land_ref: Option<&str>, tip: &str) -> Option<bool> {
    (!(tip.is_empty() || tip == "none"))
        .then(|| land_ref.is_some_and(|l| env.git.is_ancestor(repo, tip, l)))
}

fn branches(env: &Env, repo: &str, land_ref: Option<&str>, rows: &[Certified]) -> Vec<Branch> {
    rows.iter()
        .map(|r| {
            let branch = env
                .git
                .ref_exists(repo, &format!("refs/heads/spira/{}", r.id));
            Branch {
                id: r.id.clone(),
                branch,
                landed: branch
                    .then(|| landed(env, repo, land_ref, &r.tip))
                    .flatten(),
            }
        })
        .collect()
}

/// `queue.read`: which of the asked rows have a branch and a tip not yet landed, whether the
/// throttle stamp is there, which alarms the intake holds and, when asked, who holds the locks.
pub fn queue_read(env: &Env, text: &str) -> Result<String, String> {
    let ask: QueueAsk = input("queue.read", text)?;
    let run = run_dir(env)?;
    let repo = env.repos.checkout(&(env.cfg)("SPIRA_HOME_REPO")?)?;
    let land_ref = (env.getenv)("SPIRA_TC_LAND_REF").or_else(|| {
        env.repos
            .landref(&(env.cfg)("SPIRA_HOME_REPO").unwrap_or_default())
    });
    let mut seen = QueueSeen {
        rows: branches(env, &repo, land_ref.as_deref(), &ask.rows),
        stamped: stamp_path(env, &run).is_file(),
        noted: noted(&run),
        ..QueueSeen::default()
    };
    if ask.locks {
        let queue = PathBuf::from((env.cfg)("SPIRA_QUEUE_DIR")?);
        let files = watchtower::lock_holders::lock_files(&run, &queue);
        seen.lock_files = files.len();
        seen.holders = watchtower::lock_holders::holders(&files)
            .into_iter()
            .map(|h| Holder {
                lock: h.lock.display().to_string(),
                pid: h.pid,
                who: h.who,
                alive: h.alive,
            })
            .collect();
    }
    said("queue.read", &seen)
}

/// `repo.branches`: the first registered repository holding each asked branch, and whether it
/// lands by pull request.
pub fn repo_branches(env: &Env, text: &str) -> Result<String, String> {
    let ask: BranchesAsk = input("repo.branches", text)?;
    let run = run_dir(env)?;
    let roots = env.repos.roots()?;
    let mut found = vec![];
    for id in ask.ids {
        let refname = format!("refs/heads/spira/{id}");
        let repo = roots
            .iter()
            .find(|(_, root)| env.git.ref_exists(root, &refname))
            .map(|(name, _)| name.clone());
        let pr = match &repo {
            Some(name) => env.repos.is_pr(name)?,
            None => false,
        };
        found.push(Found { id, repo, pr });
    }
    said(
        "repo.branches",
        &BranchesSeen {
            found,
            noted: noted(&run),
        },
    )
}

/// `alarms.held`: the references the intake holds an alarm for.
pub fn alarms_held(env: &Env) -> Result<String, String> {
    said(
        "alarms.held",
        &HeldSeen {
            noted: noted(&run_dir(env)?),
        },
    )
}

/// `stack-conflicts.read`: each prerequisite's stack-conflict marker, as its recorded tip and age.
pub fn stack_conflicts(env: &Env) -> Result<String, String> {
    use spira_config::stack_conflict as markers;
    let run = run_dir(env)?;
    said(
        "stack-conflicts.read",
        &deciders::queue_starved::Seen {
            report_secs: markers::REPORT_AGE.as_secs(),
            markers: markers::marked(&run)
                .into_iter()
                .filter_map(|p| {
                    let (tip, age) = markers::recorded(&run, &p)?;
                    Some((p, (tip, age.as_secs())))
                })
                .collect(),
        },
    )
}

/// `push-branches.read`: each bead whose `spira/<id>` branch a push-mode repository holds, and the
/// repositories holding it.
pub fn push_branches(env: &Env) -> Result<String, String> {
    let mut branches: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (name, root) in env.repos.push_roots()? {
        for id in env.git.spira_branches(&root) {
            branches.entry(id).or_default().push(name.clone());
        }
    }
    said(
        "push-branches.read",
        &deciders::pilgrimage_close::Seen { branches },
    )
}

/// The whole lines of `file` from `offset` (the start when it is past the end), and where they end.
fn tail(file: &Path, offset: Option<u64>, legacy: &Path) -> Option<Tail> {
    let mut f = std::fs::File::open(file).ok()?;
    let len = f.metadata().ok()?.len();
    let mut from = offset
        .or_else(|| std::fs::read_to_string(legacy).ok()?.trim().parse().ok())
        .unwrap_or(0);
    if from > len {
        from = 0;
    }
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = vec![];
    f.read_to_end(&mut bytes).ok()?;
    let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let text = String::from_utf8_lossy(&bytes[..whole])
        .lines()
        .filter(|l| !l.split('\t').any(|f| UNALARMED_MARKS.contains(&f)))
        .map(|l| format!("{l}\n"))
        .collect();
    Some(Tail {
        from,
        end: from + whole as u64,
        text,
    })
}

/// The retry budgets callers gave up on between `after_ms` (exclusive) and `upto_ms`, from the
/// metrics store; no endpoint is no metrics stack.
fn spent(ask: &SlowAsk) -> Result<Vec<Spent>, String> {
    if ask.endpoint.trim().is_empty() {
        return Ok(vec![]);
    }
    let series = spira_otel::query::Store::new(Some(&ask.endpoint))
        .and_then(|s| s.export(BUDGET_SPENT_SERIES, (ask.after_ms / 1000).max(0) as u64))
        .map_err(|e| e.to_string())?;
    let mut out = vec![];
    for s in series {
        let label = |k: &str| s.labels.get(k).cloned().unwrap_or_else(|| "-".into());
        for (_, millis) in s
            .samples
            .iter()
            .filter(|(at, _)| *at > ask.after_ms && *at <= ask.upto_ms)
        {
            out.push(Spent {
                verb: label("verb"),
                caller: label("caller"),
                attempts: label("attempts"),
                millis: *millis as u64,
                last: label("last"),
            });
        }
    }
    Ok(out)
}

/// `slow-query.read`: the slow-query log past the offset, the spent retry budgets and the held alarms.
pub fn slow_query_read(env: &Env, text: &str) -> Result<String, String> {
    let ask: SlowAsk = input("slow-query.read", text)?;
    let run = run_dir(env)?;
    let log = (env.getenv)("SPIRA_SLOW_QUERY_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|| run.join("slow-queries.log"));
    said(
        "slow-query.read",
        &SlowSeen {
            log: tail(&log, ask.offset, &run.join("slow-queries.offset")),
            spent: spent(&ask),
            noted: noted(&run),
        },
    )
}

const DROP_WORDS: [&str; 2] = ["client connection went away", "connection was closed"];
/// The most of the dolt log's end that is read.
const DOLT_TAIL_BYTES: u64 = 4 << 20;

/// The minute bucket (`YYYY-MM-DDTHH:MM` of the line's own stamp) and the epoch second of a
/// client-drop warning.
fn drop_of(line: &str) -> Option<Drop> {
    if !DROP_WORDS.iter().any(|w| line.contains(w)) {
        return None;
    }
    let i = line.find("time=\"")?;
    let minute = line.get(i + 6..i + 22)?.to_string();
    let at = strand::timefmt::parse_rfc3339(line.split_once("time=\"")?.1.split('"').next()?)?;
    Some(Drop { at, minute })
}

fn dolt_tail(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(DOLT_TAIL_BYTES)))
        .ok()?;
    let mut bytes = vec![];
    f.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `dolt-log.read`: the client-drop warnings in the dolt log's last four mebibytes, the spans a
/// release activation was restarting units, the burst limits and the held alarms.
pub fn dolt_log_read(env: &Env) -> Result<String, String> {
    let run = run_dir(env)?;
    let path = (env.getenv)("SPIRA_DOLT_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|| run.join("dolt-beads.log"));
    let number = |key: &str, default: usize| {
        (env.getenv)(key)
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(default as i64)
            .max(1) as usize
    };
    let text = dolt_tail(&path);
    said(
        "dolt-log.read",
        &DoltSeen {
            present: text.is_some(),
            drops: text
                .as_deref()
                .map(|t| t.lines().filter_map(drop_of).collect())
                .unwrap_or_default(),
            spans: release::waiting::spans(&run.join("release")),
            window_mins: number("SPIRA_DOLT_DROP_WINDOW_MINS", 5),
            per_min: number("SPIRA_DOLT_DROP_PER_MIN", 30),
            noted: noted(&run),
        },
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;

    struct Fixture {
        run: PathBuf,
        envs: BTreeMap<String, String>,
        refs: Vec<(String, String)>,
        landed: Vec<String>,
        pr: Vec<String>,
    }

    impl Repos for Fixture {
        fn checkout(&self, name: &str) -> Result<String, String> {
            Ok(format!("checkout-of-{name}"))
        }
        fn roots(&self) -> Result<Vec<(String, String)>, String> {
            Ok(vec![
                ("alpha".into(), "root-a".into()),
                ("beta".into(), "root-b".into()),
            ])
        }
        fn is_pr(&self, name: &str) -> Result<bool, String> {
            Ok(self.pr.iter().any(|p| p == name))
        }
        fn landref(&self, _: &str) -> Option<String> {
            Some("origin/main".into())
        }
        fn push_roots(&self) -> Result<Vec<(String, String)>, String> {
            Ok(self
                .roots()?
                .into_iter()
                .filter(|(n, _)| !self.pr.iter().any(|p| p == n))
                .collect())
        }
    }

    impl Git for Fixture {
        fn ref_exists(&self, repo: &str, refname: &str) -> bool {
            self.refs.iter().any(|(r, n)| r == repo && n == refname)
        }
        fn ref_sha(&self, _: &str, _: &str) -> Option<String> {
            None
        }
        fn is_ancestor(&self, _: &str, tip: &str, onto: &str) -> bool {
            onto == "origin/main" && self.landed.iter().any(|t| t == tip)
        }
        fn spira_branches(&self, root: &str) -> Vec<String> {
            self.refs
                .iter()
                .filter(|(r, _)| r == root)
                .filter_map(|(_, n)| Some(n.strip_prefix("refs/heads/spira/")?.to_string()))
                .collect()
        }
    }

    fn fixture(root: &Path) -> Fixture {
        Fixture {
            run: root.to_path_buf(),
            envs: BTreeMap::new(),
            refs: vec![],
            landed: vec![],
            pr: vec![],
        }
    }

    fn with<T>(f: &Fixture, body: impl FnOnce(&Env) -> T) -> T {
        let cfg = |k: &str| match k {
            "SPIRA_RUN" => Ok(f.run.display().to_string()),
            "SPIRA_HOME_REPO" => Ok("home".to_string()),
            "SPIRA_QUEUE_DIR" => Ok(f.run.join("queue").display().to_string()),
            other => Err(format!("{other} is not set")),
        };
        let getenv = |k: &str| f.envs.get(k).cloned();
        body(&Env {
            cfg: &cfg,
            getenv: &getenv,
            repos: f,
            git: f,
        })
    }

    fn row(id: &str, tip: &str) -> Certified {
        Certified {
            id: id.into(),
            tip: tip.into(),
            since: None,
        }
    }

    #[test_id(tehy3k6)]
    #[test]
    fn a_queue_read_says_which_asked_rows_have_a_branch_and_a_tip_not_on_the_land_ref() {
        let dir = testkit::TempDir::new("source-queue");
        let mut f = fixture(dir.path());
        f.refs = vec![
            ("checkout-of-home".into(), "refs/heads/spira/sp-a".into()),
            ("checkout-of-home".into(), "refs/heads/spira/sp-b".into()),
            ("checkout-of-home".into(), "refs/heads/spira/sp-c".into()),
        ];
        f.landed = vec!["tip-b".into()];
        std::fs::write(dir.path().join("queue-throttled"), "since=x").unwrap();
        let ask = QueueAsk {
            rows: vec![
                row("sp-a", "tip-a"),
                row("sp-b", "tip-b"),
                row("sp-c", "none"),
                row("sp-d", "tip-d"),
            ],
            locks: false,
        };
        let said = with(&f, |e| queue_read(e, &serde_json::to_string(&ask).unwrap())).unwrap();
        let seen: QueueSeen = serde_json::from_str(&said).unwrap();
        let by: Vec<_> = seen
            .rows
            .iter()
            .map(|b| (b.id.as_str(), b.branch, b.landed))
            .collect();
        assert_eq!(
            by,
            [
                ("sp-a", true, Some(false)),
                ("sp-b", true, Some(true)),
                ("sp-c", true, None),
                ("sp-d", false, None)
            ]
        );
        assert!(seen.stamped && seen.holders.is_empty());
    }

    #[test_id(t3nqbwq)]
    #[test]
    fn the_land_ref_the_environment_names_stands_over_the_repo_maps_and_a_stamp_path_over_the_runs()
    {
        let dir = testkit::TempDir::new("source-queue-env");
        let mut f = fixture(dir.path());
        f.refs = vec![("checkout-of-home".into(), "refs/heads/spira/sp-a".into())];
        f.landed = vec!["tip-a".into()];
        f.envs
            .insert("SPIRA_TC_LAND_REF".into(), "elsewhere".into());
        let stamp = dir.path().join("my-stamp");
        f.envs
            .insert("SPIRA_THROTTLE_STAMP".into(), stamp.display().to_string());
        std::fs::write(&stamp, "since=x").unwrap();
        let ask = serde_json::to_string(&QueueAsk {
            rows: vec![row("sp-a", "tip-a")],
            locks: false,
        })
        .unwrap();
        let seen: QueueSeen =
            serde_json::from_str(&with(&f, |e| queue_read(e, &ask)).unwrap()).unwrap();
        assert_eq!(
            seen.rows[0].landed,
            Some(false),
            "the fixture lands only on origin/main"
        );
        assert!(seen.stamped);
    }

    #[test_id(top3ixj)]
    #[test]
    fn a_queue_read_asked_for_the_locks_names_each_held_one_and_how_many_files_there_are() {
        let dir = testkit::TempDir::new("source-queue-locks");
        let f = fixture(dir.path());
        std::fs::write(dir.path().join("landing.lock"), "").unwrap();
        let ask = serde_json::to_string(&QueueAsk {
            rows: vec![],
            locks: true,
        })
        .unwrap();
        let held = std::fs::File::open(dir.path().join("landing.lock")).unwrap();
        held.lock().unwrap();
        let seen: QueueSeen =
            serde_json::from_str(&with(&f, |e| queue_read(e, &ask)).unwrap()).unwrap();
        assert_eq!(seen.lock_files, 1);
        assert_eq!(seen.holders.len(), 1);
        assert!(seen.holders[0].lock.ends_with("landing.lock") && seen.holders[0].suspect());
    }

    #[test_id(tcauobk)]
    #[test]
    fn a_branch_is_found_in_the_first_repository_that_holds_it_and_reports_how_that_repository_lands(
    ) {
        let dir = testkit::TempDir::new("source-branches");
        let mut f = fixture(dir.path());
        f.refs = vec![
            ("root-b".into(), "refs/heads/spira/sp-b".into()),
            ("root-a".into(), "refs/heads/spira/sp-a".into()),
            ("root-b".into(), "refs/heads/spira/sp-a".into()),
        ];
        f.pr = vec!["beta".into()];
        let ask = serde_json::to_string(&BranchesAsk {
            ids: vec!["sp-a".into(), "sp-b".into(), "sp-none".into()],
        })
        .unwrap();
        let seen: BranchesSeen =
            serde_json::from_str(&with(&f, |e| repo_branches(e, &ask)).unwrap()).unwrap();
        let by: Vec<_> = seen
            .found
            .iter()
            .map(|x| (x.id.as_str(), x.repo.as_deref(), x.pr))
            .collect();
        assert_eq!(
            by,
            [
                ("sp-a", Some("alpha"), false),
                ("sp-b", Some("beta"), true),
                ("sp-none", None, false)
            ]
        );
    }

    #[test_id(tdxcjqb)]
    #[test]
    fn every_push_mode_repository_branch_is_listed_with_the_repositories_holding_it_and_pr_ones_are_left_out(
    ) {
        let dir = testkit::TempDir::new("source-push-branches");
        let mut f = fixture(dir.path());
        f.refs = vec![
            ("root-a".into(), "refs/heads/spira/sp-a".into()),
            ("root-a".into(), "refs/heads/spira/sp-b".into()),
            ("root-b".into(), "refs/heads/spira/sp-b".into()),
            ("root-a".into(), "refs/heads/other".into()),
        ];
        f.pr = vec!["beta".into()];
        let seen: deciders::pilgrimage_close::Seen =
            serde_json::from_str(&with(&f, push_branches).unwrap()).unwrap();
        assert_eq!(
            seen.branches,
            [
                ("sp-a".to_string(), vec!["alpha".to_string()]),
                ("sp-b".to_string(), vec!["alpha".to_string()]),
            ]
            .into()
        );
    }

    #[test_id(tha4e2u)]
    #[test]
    fn each_stack_conflict_marker_is_read_as_its_recorded_tip_and_age_with_the_age_that_reports_it()
    {
        let dir = testkit::TempDir::new("source-stack-conflicts");
        let f = fixture(dir.path());
        let none: deciders::queue_starved::Seen =
            serde_json::from_str(&with(&f, stack_conflicts).unwrap()).unwrap();
        assert!(none.markers.is_empty());
        spira_config::stack_conflict::record(dir.path(), "sp-p", "tip1");
        let seen: deciders::queue_starved::Seen =
            serde_json::from_str(&with(&f, stack_conflicts).unwrap()).unwrap();
        assert_eq!(
            seen.report_secs,
            spira_config::stack_conflict::REPORT_AGE.as_secs()
        );
        assert_eq!(seen.markers.keys().collect::<Vec<_>>(), ["sp-p"]);
        assert_eq!(seen.markers["sp-p"].0, "tip1");
    }

    #[test_id(t1ocvcr)]
    #[test]
    fn the_slow_log_is_read_in_whole_lines_from_the_offset_without_the_lines_the_store_marks_as_its_own(
    ) {
        let dir = testkit::TempDir::new("source-slow");
        let log = dir.path().join("slow-queries.log");
        std::fs::write(
            &log,
            "1\tshow\tc\t900\tSELECT\n2\tshow\tc\t900\tSELECT\trestart=1\n3\tshow\tc\t900\tSELECT\tcontent_store_unreachable=1\n4\tshow\tc\t1\tparti",
        )
        .unwrap();
        let legacy = dir.path().join("slow-queries.offset");
        let first = tail(&log, None, &legacy).unwrap();
        assert_eq!(
            (first.from, first.text.as_str()),
            (0, "1\tshow\tc\t900\tSELECT\n")
        );
        assert_eq!(first.end as usize, "1\tshow\tc\t900\tSELECT\n2\tshow\tc\t900\tSELECT\trestart=1\n3\tshow\tc\t900\tSELECT\tcontent_store_unreachable=1\n".len());
        let again = tail(&log, Some(first.end), &legacy).unwrap();
        assert_eq!((again.text.as_str(), again.end), ("", first.end));
        let past = tail(&log, Some(9_999), &legacy).unwrap();
        assert_eq!(past.from, 0);
        std::fs::write(&legacy, "23").unwrap();
        assert_eq!(tail(&log, None, &legacy).unwrap().from, 23);
        assert_eq!(tail(&dir.path().join("none.log"), None, &legacy), None);
    }

    #[test_id(tqoqbfy)]
    #[test]
    fn a_slow_query_read_with_no_metrics_endpoint_has_no_spent_budgets_and_no_log_is_none() {
        let dir = testkit::TempDir::new("source-slow-read");
        let f = fixture(dir.path());
        let ask = serde_json::to_string(&SlowAsk::default()).unwrap();
        let seen: SlowSeen =
            serde_json::from_str(&with(&f, |e| slow_query_read(e, &ask)).unwrap()).unwrap();
        assert_eq!((seen.log, seen.spent), (None, Ok(vec![])));
    }

    #[test_id(t8mfm88)]
    #[test]
    fn a_dolt_log_line_of_a_dropped_client_reads_as_its_minute_and_second_and_other_lines_do_not() {
        let line =
            r#"time="2026-12-09T10:15:30-08:00" level=warning msg="client connection went away""#;
        let d = drop_of(line).unwrap();
        assert_eq!(d.minute, "2026-12-09T10:15");
        assert_eq!(
            d.at,
            strand::timefmt::parse_rfc3339("2026-12-09T10:15:30-08:00").unwrap()
        );
        assert!(
            drop_of(r#"time="2026-12-09T10:15:30-08:00" msg="connection was closed""#).is_some()
        );
        assert!(drop_of(r#"time="2026-12-09T10:15:30-08:00" msg="all well""#).is_none());
        assert!(drop_of("client connection went away, no stamp").is_none());
    }

    #[test_id(ta9ob7q)]
    #[test]
    fn a_dolt_read_names_the_drops_the_limits_the_environment_gives_and_no_log_as_absent() {
        let dir = testkit::TempDir::new("source-dolt");
        let mut f = fixture(dir.path());
        let none: DoltSeen = serde_json::from_str(&with(&f, dolt_log_read).unwrap()).unwrap();
        assert!(!none.present && none.drops.is_empty());
        assert_eq!((none.window_mins, none.per_min), (5, 30));
        std::fs::write(
            dir.path().join("dolt-beads.log"),
            "time=\"2026-12-09T10:15:30-08:00\" msg=\"connection was closed\"\nunrelated\n",
        )
        .unwrap();
        f.envs.insert("SPIRA_DOLT_DROP_PER_MIN".into(), "7".into());
        let seen: DoltSeen = serde_json::from_str(&with(&f, dolt_log_read).unwrap()).unwrap();
        assert!(seen.present);
        assert_eq!((seen.drops.len(), seen.per_min), (1, 7));
    }

    #[test_id(tk3f57l)]
    #[test]
    fn the_alarms_held_are_the_references_in_the_intakes_state_file() {
        let dir = testkit::TempDir::new("source-held");
        let f = fixture(dir.path());
        let seen: HeldSeen = serde_json::from_str(&with(&f, alarms_held).unwrap()).unwrap();
        assert!(seen.noted.is_empty());
    }
}
