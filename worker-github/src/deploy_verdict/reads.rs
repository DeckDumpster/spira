use super::runs::{acceptance_failure_lines_from, acceptance_run_from, deploy_run_from};
use super::{DeployRun, RepoObs};
use crate::forge::{self, failure_lines_from, slug, Forge, Get};
use deciders::deploy_verdict;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use task_kernel::git_read::git_ok_with;
use task_kernel::world::{map_rows, MapRow, World};

/// What the deploy watcher takes from the landing group: the commit a ref names in `repo`.
pub type Rev<'a> = dyn Fn(&Path, &Path, &str) -> Result<String, String> + 'a;

fn registry() -> Result<spira_config::repos::Registry, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    Ok(spira_config::repos::Registry::from_env(Default::default(), &home))
}

#[derive(Default)]
pub struct PrTarget {
    pub name: String,
    pub slug: Option<String>,
    pub path: PathBuf,
    /// A `queue.local` repo's publish ref as the checkout holds it.
    pub tip: Option<String>,
    /// The harness is live by release activation, so it gets no deploy verdict.
    pub home: bool,
}

/// Reads `<sha>:<file>` from a checkout; `None` when it is not there to read.
pub type Blob<'a> = dyn Fn(&Path, &str) -> Option<String> + 'a;

const DEPLOY_DECLARATION: &str = ".spira/deploy.toml";

fn declared_deploy(repo: &Path, sha: &str, blob: &Blob) -> Option<String> {
    let table: toml::Table = blob(repo, &format!("{sha}:{DEPLOY_DECLARATION}"))?
        .parse()
        .ok()?;
    table
        .get("after_landing")?
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

/// Where a `queue.local` repo's landings are published, and that remote's commit as the checkout
/// holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Published {
    remote: String,
    tip: Option<String>,
}

/// The mapped checkouts the forge can answer for: a `queue.local` one only when it publishes to GitHub.
fn pr_targets(
    rows: Vec<MapRow>,
    home_repo: &str,
    published: &dyn Fn(&MapRow) -> Option<Published>,
) -> Vec<PrTarget> {
    rows.into_iter()
        .filter(|r| Path::new(&r.path).join(".git").is_dir())
        .filter_map(|r| {
            let path = PathBuf::from(&r.path);
            let (local, home) = (r.land == "queue.local", r.name == home_repo);
            let published = (local && !home).then(|| published(&r)).flatten();
            let url = published
                .as_ref()
                .and_then(|p| forge::remote_url(&path, &p.remote))
                .or_else(|| forge::origin_url(&path));
            let slug = match url.filter(|_| local) {
                Some(url) => forge::github_slug_of(&url),
                None => slug(&path),
            }?;
            let tip = published.and_then(|p| p.tip);
            Some(PrTarget {
                name: r.name,
                slug: Some(slug),
                path,
                tip,
                home,
            })
        })
        .collect()
}

/// `None` for a repo that publishes nowhere. Nothing is fetched; a ref that cannot be read is
/// reported, because its landings get no verdict until it can.
fn published_to(
    rev: &Rev,
    reg: &spira_config::repos::Registry,
    git: &Path,
    r: &MapRow,
) -> Option<Published> {
    let env = BTreeMap::new();
    if spira_config::repos::publishes_nowhere(reg, &r.name, &env) {
        return None;
    }
    let Some((remote, branch)) = spira_config::repos::publish_forge(reg, &r.name, &env) else {
        eprintln!(
            "deploy.verdict: {}: no publish target resolves, so no forge tip is read",
            r.name
        );
        return None;
    };
    let tip = rev(
            git,
            Path::new(&r.path),
            &format!("refs/remotes/{remote}/{branch}"),
        )
        .inspect_err(|e| eprintln!("deploy.verdict: {}: no forge tip is read: {e}", r.name))
        .ok();
    Some(Published { remote, tip })
}

/// The forge's word on each target's deploy runs and, for the home repo, its acceptance run.
pub fn pr_snapshot_from(
    targets: &[PrTarget],
    forge: &Forge,
    carry: &deploy_verdict::Carry,
    blob: &Blob,
) -> Result<String, String> {
    let mut repos = vec![];
    for t in targets {
        let prev = carry.repos.get(&t.name).cloned().unwrap_or_default();
        let mut obs = RepoObs {
            tip: t.tip.clone(),
            home: t.home,
            ..RepoObs::default()
        };
        if let Some(slug) = &t.slug {
            obs.slug = slug.clone();
            if t.home {
                obs.acceptance =
                    acceptance_run_judged(&|caller, path| forge.try_get(caller, path), slug).ok();
            } else {
                let moved = t.tip.as_deref().filter(|tip| prev.moved_to(tip));
                for sha in prev.deploys.iter().map(|d| d.sha.as_str()).chain(moved) {
                    let Ok(run) =
                        judged_run(&|caller, path| forge.try_get(caller, path), slug, sha)
                    else {
                        continue;
                    };
                    let completed = matches!(run, DeployRun::Completed(_));
                    obs.runs.insert(sha.to_string(), run);
                    if !completed {
                        obs.declared.extend(
                            declared_deploy(&t.path, sha, blob).map(|text| (sha.to_string(), text)),
                        );
                    }
                }
            }
        }
        repos.push((t.name.clone(), obs));
    }
    forge.report_spend();
    serde_json::to_string(&deploy_verdict::Snapshot { repos }).map_err(|e| e.to_string())
}

/// The listed deploy run of a commit, with its failure lines when it did not succeed.
fn judged_run(get: &Get, slug: &str, sha: &str) -> Result<DeployRun, String> {
    with_failure_lines(
        get,
        slug,
        deploy_run_from(get, slug, sha)?,
        failure_lines_from,
    )
}

/// The newest completed daily acceptance run, with its failure lines when it did not succeed.
fn acceptance_run_judged(get: &Get, slug: &str) -> Result<DeployRun, String> {
    with_failure_lines(
        get,
        slug,
        acceptance_run_from(get, slug)?,
        acceptance_failure_lines_from,
    )
}

fn with_failure_lines(
    get: &Get,
    slug: &str,
    mut listed: DeployRun,
    read: fn(&Get, &str, u64) -> Result<Vec<String>, String>,
) -> Result<DeployRun, String> {
    if let DeployRun::Completed(run) = &mut listed {
        if run.conclusion != "success" {
            match read(get, slug, run.id) {
                Ok(lines) => run.failed = fitted(lines),
                Err(why) => run.unread = Some(why),
            }
        }
    }
    Ok(listed)
}

/// The snapshot is journaled in one bounded row, and no condition says more than one line's bytes.
fn fitted(lines: Vec<String>) -> Vec<String> {
    let mut room = task_kernel::watch_topics::LINE_BYTES;
    let cut = lines.into_iter().map_while(|mut line| {
        (room > 0).then(|| {
            task_kernel::watch_topics::cut(&mut line, room);
            room = room.saturating_sub(line.len());
            line
        })
    });
    cut.collect()
}

/// `targets`, and a target the forge is not asked about for each mapped repo that holds a failed
/// deploy and did not resolve this pass: only leaving the map ends its condition unseen.
fn keeping_red(
    mut targets: Vec<PrTarget>,
    mapped: &[String],
    carry: &deploy_verdict::Carry,
) -> Vec<PrTarget> {
    let held = |name: &String| {
        carry
            .repos
            .get(name)
            .is_some_and(|rc| rc.deploy_red.is_some())
            && !targets.iter().any(|t| t.name == *name)
    };
    let unresolved: Vec<PrTarget> = mapped
        .iter()
        .filter(|name| held(name))
        .map(|name| PrTarget {
            name: name.clone(),
            ..PrTarget::default()
        })
        .collect();
    targets.extend(unresolved);
    targets
}

/// The forge tips and deploy runs of the mapped repositories, for the carry in `input`.
pub fn pr_snapshot(
    world: &World,
    forge: &Forge,
    rev: &Rev,
    input: &str,
) -> Result<String, String> {
    let carry: deploy_verdict::Carry = serde_json::from_str(input).unwrap_or_default();
    let rows = fs::read_to_string(&world.repo_map)
        .map(|t| map_rows(&t))
        .map_err(|e| format!("{}: {e}", world.repo_map.display()))?;
    let git = world.git_bin.as_deref().unwrap_or(Path::new("git"));
    let reg = registry()
        .inspect_err(|e| eprintln!("deploy.verdict: no forge tip is read: {e}"))
        .ok();
    let reg = reg.map(|r| match &world.git_bin {
        Some(bin) => r.with_git(bin.clone()),
        None => r,
    });
    let home = reg
        .as_ref()
        .map_or(world.home_repo.as_str(), |reg| reg.home_repo());
    let mapped: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
    let targets = pr_targets(rows, home, &|r| {
        reg.as_ref()
            .and_then(|reg| published_to(rev, reg, git, r))
    });
    let targets = keeping_red(targets, &mapped, &carry);
    pr_snapshot_from(&targets, forge, &carry, &|repo, spec| {
        git_ok_with(git, repo, &["cat-file", "blob", spec])
            .ok()
            .map(|out| String::from_utf8_lossy(&out).into_owned())
    })
}
