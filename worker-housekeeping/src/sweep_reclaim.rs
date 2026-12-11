//! The runners of `sweep.reclaim`: the host's snapshot, the removals, the cache trim, the log caps
//! and the git maintenance, in this process.

use deciders::sweep_reclaim::{
    Backlog, CacheFile, Candidate, LogFile, Snapshot, Verdict, CACHE_DIR_KEY, LOG_CAP_KEY,
    LOG_KEEP_KEY, MAINTAIN_DEADLINE_MS, STORE_ROOT_KEY, TMP_IDLE_KEY, TMP_ROOT_KEY,
};
pub use deciders::sweep_reclaim::{Repo, CAP_LOG, MAINTAIN, OBSERVE, REMOVE_TMP, TRIM_CACHE};

/// Appended to by the runtime and the reconciler themselves, so no unit file names it.
const RECONCILER_LOG: &str = "reconciler.log";
/// The only git maintenance tasks ever run: both lossless, neither prunes reachable history.
const MAINTAIN_ARGS: &[&str] = &[
    "maintenance",
    "run",
    "--task=loose-objects",
    "--task=incremental-repack",
];
const MIB: u64 = 1 << 20;

/// What the runners read: the row's pinned keys, and the unit dir from the process environment.
#[derive(Default)]
pub struct Pinned {
    pub cache_dir: Option<std::path::PathBuf>,
    pub tmp_root: Option<std::path::PathBuf>,
    pub tmp_idle_secs: u64,
    pub run_dir: Option<std::path::PathBuf>,
    pub unit_dir: Option<std::path::PathBuf>,
    pub log_cap_bytes: u64,
    pub log_keep: u64,
}

fn cache_dir(
    get: &dyn Fn(&str) -> Result<String, String>,
) -> Result<Option<std::path::PathBuf>, String> {
    for k in [CACHE_DIR_KEY, STORE_ROOT_KEY] {
        let v = get(k)?;
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        return if std::path::Path::new(v).is_absolute() {
            Ok(Some(v.into()))
        } else {
            Err(format!("{k} must be an absolute path, got {v:?}"))
        };
    }
    let run = get("SPIRA_RUN")?;
    Ok(Some(std::path::Path::new(run.trim()).join("sccache-dav")).filter(|d| d.is_absolute()))
}

impl Pinned {
    pub fn read(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Pinned, String> {
        let dir = |k: &str| {
            get(k).map(|v| {
                Some(v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .map(std::path::PathBuf::from)
            })
        };
        let num = |k: &str| {
            get(k).and_then(|v| {
                v.trim()
                    .parse::<u64>()
                    .map_err(|_| format!("{k} must be a whole number, got {v:?}"))
            })
        };
        Ok(Pinned {
            cache_dir: cache_dir(get)?,
            tmp_root: dir(TMP_ROOT_KEY)?,
            tmp_idle_secs: num(TMP_IDLE_KEY)? * 3_600,
            run_dir: dir("SPIRA_RUN")?.filter(|d| d.is_absolute()),
            // The installer's own resolution, so the units are read from where it put them.
            unit_dir: Some(install::bootstrap::unit_dir()),
            log_cap_bytes: num(LOG_CAP_KEY)? * MIB,
            log_keep: num(LOG_KEEP_KEY)?,
        })
    }
}

fn epoch_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn to_candidates(planned: Vec<reclaim::Candidate>) -> Vec<Candidate> {
    planned
        .into_iter()
        .map(|c| Candidate {
            path: c.path.display().to_string(),
            bytes: c.bytes,
            age: c.age,
            verdict: match c.verdict {
                reclaim::Verdict::Reclaim => Verdict::Reclaim,
                reclaim::Verdict::Skip(why) if why == "symlink" => Verdict::Symlink,
                reclaim::Verdict::Skip(why) if why.starts_with("holds a socket") => {
                    Verdict::Special
                }
                reclaim::Verdict::Skip(_) => Verdict::Fresh,
            },
        })
        .collect()
}

fn log_targets(p: &Pinned) -> Vec<std::path::PathBuf> {
    let Some(run) = p.run_dir.as_deref() else {
        return vec![];
    };
    let mut targets = p
        .unit_dir
        .as_deref()
        .map(|u| reclaim::unit_log_targets(u, run))
        .unwrap_or_default();
    let own = run.join(RECONCILER_LOG);
    if !targets.contains(&own) {
        targets.push(own);
    }
    targets
}

fn log_sizes(p: &Pinned) -> Vec<LogFile> {
    log_targets(p)
        .into_iter()
        .filter_map(|path| {
            let meta = std::fs::symlink_metadata(&path)
                .ok()
                .filter(|m| m.is_file())?;
            Some(LogFile {
                path: path.display().to_string(),
                bytes: meta.len(),
            })
        })
        .collect()
}

/// The repo map does not hold the wiki checkout, whose export commits would otherwise stay loose.
pub fn with_wiki(mut repos: Vec<Repo>, wiki: &str) -> Vec<Repo> {
    if !wiki.trim().is_empty() {
        repos.push(Repo {
            name: "wiki".into(),
            path: wiki.into(),
            ..Repo::default()
        });
    }
    repos
}

/// The runner of [`OBSERVE`]: the host's facts, read in this process.
pub fn observe(p: &Pinned, mut repos: Vec<Repo>) -> Result<String, String> {
    for r in repos.iter_mut().filter(|r| r.error.is_empty()) {
        r.backlog = reclaim::git_backlog(std::path::Path::new(&r.path))
            .ok()
            .map(|b| Backlog {
                loose: b.loose,
                unindexed_packs: b.unindexed_packs,
            });
    }
    let now = epoch_now();
    let tmp = p
        .tmp_root
        .as_deref()
        .map(|r| {
            to_candidates(reclaim::tmp_plan(
                r,
                reclaim::own_uid(),
                now,
                p.tmp_idle_secs,
            ))
        })
        .unwrap_or_default();
    let cache = p
        .cache_dir
        .as_deref()
        .map(|d| reclaim::cache_files(d, now))
        .unwrap_or_default()
        .into_iter()
        .map(|(mtime, bytes, path)| CacheFile {
            mtime,
            bytes,
            path: path.display().to_string(),
        })
        .collect();
    serde_json::to_string(&Snapshot {
        repos,
        cache,
        tmp,
        logs: log_sizes(p),
    })
    .map_err(|e| e.to_string())
}

/// The runner of [`REMOVE_TMP`]: re-plans the tmp root at act time and removes `path` only when
/// it is still a top-level directory there and still reclaimable.
pub fn remove_tmp(p: &Pinned, path: &str) -> Result<String, String> {
    let root = p
        .tmp_root
        .as_deref()
        .ok_or("no tmp root is configured — refusing")?;
    let path = std::path::Path::new(path);
    let c = reclaim::tmp_plan(root, reclaim::own_uid(), epoch_now(), p.tmp_idle_secs)
        .into_iter()
        .find(|c| c.path == path)
        .ok_or_else(|| {
            format!(
                "{} is not a directory of {} this process owns — refusing",
                path.display(),
                root.display()
            )
        })?;
    if let reclaim::Verdict::Skip(why) = c.verdict {
        return Err(format!(
            "{} is not reclaimable at act time ({why}) — refusing",
            path.display()
        ));
    }
    std::fs::remove_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!(
        "reclaimed {} {} MiB age {}s",
        path.display(),
        c.bytes >> 20,
        c.age
    ))
}

/// The runner of [`TRIM_CACHE`]: removes the chosen files, each still under the cache dir and
/// not a `.tmp` younger than an hour.
pub fn trim_cache(p: &Pinned, input: &str) -> Result<String, String> {
    let dir = p
        .cache_dir
        .as_deref()
        .ok_or("no cache store root resolves — refusing")?;
    let chosen: Vec<String> = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let live: std::collections::BTreeMap<String, u64> = reclaim::cache_files(dir, epoch_now())
        .into_iter()
        .map(|(_, b, path)| (path.display().to_string(), b))
        .collect();
    let (mut n, mut freed) = (0u64, 0u64);
    for f in chosen.iter().filter_map(|f| live.get(f).map(|b| (f, *b))) {
        if std::fs::remove_file(f.0).is_ok() {
            n += 1;
            freed += f.1;
        }
    }
    Ok(format!(
        "cache {}: trimmed {n} file(s), {} MiB",
        dir.display(),
        freed >> 20
    ))
}

/// The runner of [`CAP_LOG`]: re-reads the targets at act time and caps `path` only when it is one.
pub fn cap_log(p: &Pinned, path: &str) -> Result<String, String> {
    let path = std::path::Path::new(path);
    if !log_targets(p).iter().any(|t| t == path) {
        return Err(format!(
            "{} is not a log a unit appends to in the run dir — refusing",
            path.display()
        ));
    }
    Ok(match reclaim::cap_log(path, p.log_cap_bytes, p.log_keep)? {
        reclaim::CapOutcome::Within { bytes } => {
            format!("{}: {bytes} bytes, within the cap", path.display())
        }
        reclaim::CapOutcome::Capped { kept, dropped } => format!(
            "{}: capped, {kept} bytes kept in .1, {dropped} bytes dropped",
            path.display()
        ),
    })
}

/// `count:` of `git count-objects -v`: the loose objects.
fn loose_count(proc: &dyn runtime::ports::Proc, path: &str) -> Result<u64, String> {
    // batch-job: counting loose objects walks the whole object store, cold
    let spec = runtime::ports::ProcSpec {
        prog: "git".into(),
        args: ["-C", path, "count-objects", "-v"]
            .map(String::from)
            .to_vec(),
        stdin: vec![],
        deadline: std::time::Duration::from_secs(120),
    };
    let out = proc.run(&spec)?;
    if out.code != Some(0) {
        return Err(format!(
            "git count-objects -v exit {:?}: {}",
            out.code,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("count: ")?.trim().parse().ok())
        .ok_or_else(|| "git count-objects -v printed no count".into())
}

/// A held `objects/maintenance.lock` makes `git maintenance run` exit 0 having done nothing. One older
/// than twice the effect's deadline has no live holder and is removed; a younger one is an error.
fn clear_stale_lock(proc: &dyn runtime::ports::Proc, path: &str) -> Result<bool, String> {
    let spec = runtime::ports::ProcSpec {
        prog: "git".into(),
        args: [
            "-C",
            path,
            "rev-parse",
            "--git-path",
            "objects/maintenance.lock",
        ]
        .map(String::from)
        .to_vec(),
        stdin: vec![],
        deadline: std::time::Duration::from_secs(5),
    };
    let out = proc.run(&spec)?;
    if out.code != Some(0) {
        return Err(format!(
            "git rev-parse exit {:?}: {}",
            out.code,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let lock = std::path::Path::new(path).join(String::from_utf8_lossy(&out.stdout).trim());
    let Ok(meta) = std::fs::metadata(&lock) else {
        return Ok(false);
    };
    let age = meta
        .modified()
        .ok()
        .and_then(|m| m.elapsed().ok())
        .map_or(0, |a| a.as_secs());
    if age <= 2 * MAINTAIN_DEADLINE_MS / 1000 {
        return Err(format!(
            "{} is held (age {age}s), so maintenance would do nothing",
            lock.display()
        ));
    }
    std::fs::remove_file(&lock).map_err(|e| format!("{}: {e}", lock.display()))?;
    Ok(true)
}

/// The runner of [`MAINTAIN`]: the two lossless maintenance tasks on one checkout, reporting its
/// loose objects before and after. A failure names the repo and carries git's own stderr.
pub fn maintain(proc: &dyn runtime::ports::Proc, input: &str) -> Result<String, String> {
    let repo: Repo = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let fail = |e: String| format!("{} ({}): {e}", repo.name, repo.path);
    if !repo.error.is_empty() {
        return Err(fail(repo.error.clone()));
    }
    let before = loose_count(proc, &repo.path).map_err(fail)?;
    let cleared = clear_stale_lock(proc, &repo.path).map_err(fail)?;
    // `loose-objects` packs on one run and deletes the packed copies on the next, so a pass runs it twice.
    for tasks in [MAINTAIN_ARGS, &MAINTAIN_ARGS[..3]] {
        let mut args = vec!["-C".to_string(), repo.path.clone()];
        args.extend(tasks.iter().map(|a| a.to_string()));
        let out = proc
            .run(&runtime::ports::ProcSpec {
                prog: "git".into(),
                args,
                stdin: vec![],
                deadline: std::time::Duration::from_millis(MAINTAIN_DEADLINE_MS),
            })
            .map_err(fail)?;
        if out.code != Some(0) {
            return Err(fail(format!(
                "git maintenance exit {:?}: {}",
                out.code,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }
    let after = loose_count(proc, &repo.path).map_err(fail)?;
    Ok(format!(
        "{}: loose objects {before} before, {after} after{}",
        repo.name,
        if cleared {
            " (removed a stale maintenance.lock)"
        } else {
            ""
        }
    ))
}

/// Every checkout of the repo map, as the registry resolves it. An unreadable map is one
/// row carrying the error, so a caller's other work goes on and the failure is still reported.
pub fn repos(world: &task_kernel::world::World) -> Vec<Repo> {
    let map = match std::fs::read_to_string(&world.repo_map) {
        Ok(m) => m,
        Err(e) => {
            return vec![Repo {
                name: "repo map".into(),
                error: format!("{}: {e}", world.repo_map.display()),
                ..Repo::default()
            }]
        }
    };
    let env = std::collections::BTreeMap::from([(
        "SPIRA_HOME_REPO".to_string(),
        world.home_repo.clone(),
    )]);
    let reg = spira_config::repos::Registry::new(Some(&map), &env, std::path::Path::new(""));
    reg.names()
        .into_iter()
        .map(|name| Repo {
            path: reg.root(&name).unwrap_or_default(),
            name,
            ..Repo::default()
        })
        .collect()
}
