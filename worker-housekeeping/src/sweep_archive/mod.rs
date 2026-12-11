//! The runners of `sweep.archive`: the walk of the transcript roots, each body's incremental
//! compression, the index, and the reclaim of retired worktrees' project directories.

use std::collections::BTreeMap;

use deciders::sweep_archive::Store;
pub use deciders::sweep_archive::{INDEX, OBSERVE, RECLAIM, STORE};

pub mod archive;
pub mod live;

/// The paths from the pinned config; `HOME` names the default projects dir the script exempts.
pub fn paths(
    get: &dyn Fn(&str) -> Result<String, String>,
    home: &std::path::Path,
    spec: &str,
) -> Result<archive::Paths, String> {
    let doc = spira_config::load(std::path::Path::new(spec))?;
    let mut roots: BTreeMap<std::path::PathBuf, String> = BTreeMap::new();
    for (label, root) in doc
        .persona
        .iter()
        .filter(|(rune, _)| !rune.is_empty() && !rune.contains('/'))
        .flat_map(|(rune, p)| {
            let dirs = p.claude_config_dirs();
            let many = dirs.len() > 1;
            dirs.into_iter().map(move |d| {
                let label = if many {
                    format!("{rune}/{}", spira_config::claude_usage::account_key(&d))
                } else {
                    rune.clone()
                };
                (label, d.join("projects"))
            })
        })
    {
        let first = roots.entry(root).or_insert_with(|| label.clone());
        if label < *first {
            *first = label;
        }
    }
    let extra = roots
        .into_iter()
        .map(|(root, label)| (label, root))
        .collect();
    Ok(archive::Paths {
        archive: get("SPIRA_ARCHIVE")?.into(),
        projects: get("SPIRA_TOKEN_PROJECTS")?.into(),
        default_projects: home.join(".claude").join("projects"),
        extra,
        worktree_root: std::path::Path::new(&get("SPIRA_RUN")?).join("worktree"),
    })
}

/// `sweep.archive`'s paths from the pinned config; the home directory names the default
/// transcript directory the sweep does not refuse on.
pub fn archive_paths() -> Result<archive::Paths, String> {
    paths(
        &spira_config::process::cfg,
        &std::env::home_dir().unwrap_or_default(),
        &spira_config::process::spec()?,
    )
}

/// The runner of `sweep.archive.observe`: this process's one [`live::Sweeper`], so its first call is the pass after a start.
pub fn observe(p: &archive::Paths) -> Result<String, String> {
    static SWEEPER: std::sync::LazyLock<std::sync::Mutex<live::Sweeper>> =
        std::sync::LazyLock::new(Default::default);
    let snapshot = SWEEPER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .observe(p)?;
    if snapshot.projects_dir_configured && !snapshot.projects_dir_exists {
        return Err(
            "the configured transcript directory (SPIRA_TOKEN_PROJECTS) does not exist".into(),
        );
    }
    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// The runner of `sweep.archive.reclaim`.
pub fn reclaim(p: &archive::Paths, input: &str) -> Result<String, String> {
    archive::reclaim(p, &serde_json::from_str(input).map_err(|e| e.to_string())?)
}

/// The runner of `sweep.archive.store`.
pub fn store(
    p: &archive::Paths,
    proc: &dyn runtime::ports::Proc,
    input: &str,
    metrics: Option<&str>,
) -> Result<String, String> {
    let job: Store = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let done = archive::store(p, proc, &job, now);
    push_written(metrics);
    done
}

/// The runner of `sweep.archive.index`.
pub fn index(p: &archive::Paths, metrics: Option<&str>) -> Result<String, String> {
    let done = archive::index(p);
    push_written(metrics);
    done
}

/// Every byte this process has written to the archive, by what was written: a running total per label, because the store keeps one sample per series per interval.
pub const WRITTEN: &str = "spira_archive_bytes_written";

static WRITTEN_TOTALS: std::sync::Mutex<BTreeMap<&'static str, u64>> =
    std::sync::Mutex::new(BTreeMap::new());

fn push_written(endpoint: Option<&str>) {
    let sink = spira_otel::metrics::MetricsSink::for_component(endpoint, "spira-runtime");
    for (kind, bytes) in archive::take_written() {
        let total = {
            let mut totals = WRITTEN_TOTALS.lock().unwrap_or_else(|e| e.into_inner());
            let t = totals.entry(kind).or_default();
            *t += bytes;
            *t
        };
        sink.push(
            &[spira_otel::metrics::Point::Count {
                name: WRITTEN,
                value: total,
            }],
            &[("kind", kind)],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tvh2264)]
    #[test]
    fn a_configured_transcript_directory_that_is_missing_refuses_the_observe_naming_the_key() {
        let root = testkit::TempDir::new("sweep-archive-missing");
        let paths = archive::Paths {
            archive: root.path().join("archive"),
            projects: root.path().join("absent"),
            default_projects: root.path().join("default"),
            extra: vec![],
            worktree_root: root.path().join("worktree"),
        };
        let refused = observe(&paths).unwrap_err();
        assert!(refused.contains("SPIRA_TOKEN_PROJECTS"), "{refused}");
    }
}
