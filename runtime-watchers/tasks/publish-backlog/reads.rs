use crate::publish_backlog::{self, Read};
use crate::world::{registry, Landing, Watched};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use task_kernel::world::{lc_call, map_rows, MapRow};

const REFRESH_FETCH: std::time::Duration =
    std::time::Duration::from_secs(spira_config::repo_admin::FORGE_FETCH_SECS);

/// Each queue.local checkout's forge tip, fetched in parallel and best-effort: the measurement
/// that follows reads local refs and answers from the cached tip when this fails.
fn refresh_forge_tip(
    landing: &dyn Landing,
    refs: &spira_pub::refs::RefBus,
    git: &Path,
    reg: spira_config::repos::Registry,
    r: &MapRow,
) {
    let reg = &if git == Path::new("git") {
        reg
    } else {
        reg.with_git(git.to_path_buf())
    };
    if let Some((remote, branch)) =
        spira_config::repos::publish_forge(reg, &r.name, &BTreeMap::new())
    {
        if spira_config::repos::landref(reg, &r.name).is_some_and(|base| {
            spira_config::git_refs::same_tip(
                Path::new(&r.path),
                &base,
                &format!("refs/remotes/{remote}/{branch}"),
            )
            .is_some()
        }) {
            return;
        }
        let run = || {
            landing.fetch(
                git,
                Path::new(&r.path),
                &["fetch", "--quiet", &remote, &branch],
                REFRESH_FETCH,
            )
        };
        let _ = refs.fetching(
            &r.name,
            Path::new(&r.path),
            &format!("{remote}/{branch}"),
            run,
        );
    }
}

fn forge_refresh<'a>(
    landing: &'a dyn Landing,
    refs: &'a spira_pub::refs::RefBus,
    reg: Option<spira_config::repos::Registry>,
) -> impl Fn(&Path, &MapRow) + Sync + 'a {
    move |git, r| {
        reg.iter()
            .for_each(|reg| refresh_forge_tip(landing, refs, git, reg.clone(), r))
    }
}

/// Refreshes every queue.local checkout at once, waits for all of them, then measures each.
/// Nothing here reads the refresh outcome.
fn publish_backlog_snapshot_from(
    rows: &[MapRow],
    refresh: &(dyn Fn(&MapRow) + Sync),
    measure: &dyn Fn(&str) -> Result<Option<Read>, String>,
) -> Result<String, String> {
    let local = |r: &MapRow| {
        !r.path.is_empty() && Path::new(&r.path).join(".git").is_dir() && r.land == "queue.local"
    };
    let tally = spira_config::bounded::tally();
    std::thread::scope(|s| {
        let handles: Vec<_> = rows
            .iter()
            .filter(|r| local(r))
            .map(|r| {
                s.spawn({
                    let tally = tally.clone();
                    move || spira_config::bounded::in_tally(tally, || refresh(r))
                })
            })
            .collect();
        for h in handles {
            let _ = h.join();
        }
    });
    let mut repos = vec![];
    for r in rows {
        if r.path.is_empty() {
            repos.push((
                r.name.clone(),
                Read::Blind("the repo map has no checkout for it".into()),
            ));
            continue;
        }
        if !local(r) {
            continue;
        }
        match measure(&r.name) {
            Ok(None) => {}
            Ok(Some(read)) => repos.push((r.name.clone(), read)),
            Err(why) => repos.push((
                r.name.clone(),
                Read::Blind(format!(
                    "the unpublished range could not be computed: {why}"
                )),
            )),
        }
    }
    serde_json::to_string(&publish_backlog::Snapshot { repos }).map_err(|e| e.to_string())
}

impl Watched<'_> {
    /// Per queue.local repo, how far the forge trails the landing ref, as `spira-lc unpublished` measures it.
    pub fn publish_backlog_snapshot(
        &self,
        landing: &dyn Landing,
        refs: &spira_pub::refs::RefBus,
    ) -> Result<String, String> {
        let refresh = forge_refresh(landing, refs, registry().ok());
        self.publish_backlog_through(&refresh, landing)
    }

    fn publish_backlog_through(
        &self,
        refresh: &(dyn Fn(&Path, &MapRow) + Sync),
        landing: &dyn Landing,
    ) -> Result<String, String> {
        let rows = match fs::read_to_string(&self.repo_map) {
            Ok(t) => map_rows(&t),
            Err(e) => {
                return serde_json::to_string(&publish_backlog::Snapshot {
                    repos: vec![(
                        publish_backlog::REPO_MAP_KEY.into(),
                        Read::Blind(format!("the repo map is unreadable: {e}")),
                    )],
                })
                .map_err(|e| e.to_string())
            }
        };
        let git = self.git_bin.as_deref().unwrap_or(Path::new("git"));
        publish_backlog_snapshot_from(&rows, &|r| refresh(git, r), &|name| {
            self.unpublished(landing, git, name)
        })
    }

    /// Measures the repo here and records the measurement for lc-serve; a record that cannot be
    /// written is logged and the snapshot still carries what was read. `Ok(None)` is a repo declared to publish nowhere.
    fn unpublished(
        &self,
        landing: &dyn Landing,
        git: &Path,
        name: &str,
    ) -> Result<Option<Read>, String> {
        let now = spira_config::vtime::now_epoch() as u64;
        let measurement = landing.measure(git, name, now)?;
        if let Err(e) = lc_call(
            &self.lc_socket,
            &[
                "git-fact",
                "put",
                "unpublished",
                "--json",
                &measurement.record,
            ],
        ) {
            eprintln!("publish-backlog: the measurement of {name} was not recorded: {e}");
        }
        Ok(measurement.measured.map(|m| {
            let age = now.saturating_sub(m.read_at);
            Read::Measured {
                count: m.count,
                arrival: m.oldest_arrival,
                forge_tip_age_secs: (age >= spira_store::lc_call::UNPUBLISHED_STALE_AFTER_SECS)
                    .then_some(age),
            }
        }))
    }
}
