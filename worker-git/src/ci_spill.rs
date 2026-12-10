//! `watch.ci_spill.observe`: each registered repository's landing ref and sha, and its workflows
//! at that ref when the sha is not the one already seen.

use std::collections::BTreeMap;
use std::time::Duration;

use deciders::watch_ci_spill::{Repo, Snapshot};
use runtime::ports::{Proc, ProcSpec, SysProc};
use spira_config::repos::Registry;
use task_kernel::watch_topics;

const GIT_DEADLINE_MS: u64 = 10_000;

/// One git read in `root`, bounded; its stdout when git exited 0.
fn git(root: &str, args: &[&str]) -> Option<String> {
    let mut argv = vec!["-C".to_string(), root.to_string()];
    argv.extend(args.iter().map(|a| a.to_string()));
    let out = SysProc
        .run(&ProcSpec {
            prog: "git".into(),
            args: argv,
            stdin: vec![],
            deadline: Duration::from_millis(GIT_DEADLINE_MS),
        })
        .ok()?;
    (out.code == Some(0)).then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The `.github/workflows/*.yml` then `*.yaml` blobs at `ref_`, each glob sorted as bash expands
/// it; `None` when the tree could not be read.
fn workflows(root: &str, ref_: &str) -> Option<Vec<(String, String)>> {
    let listing = git(
        root,
        &["ls-tree", "--name-only", ref_, ".github/workflows/"],
    )?;
    let mut names: Vec<&str> = listing.lines().filter(|l| !l.is_empty()).collect();
    names.sort();
    let mut out = vec![];
    for ext in [".yml", ".yaml"] {
        for path in names.iter().filter(|p| p.ends_with(ext)) {
            out.push((
                path.to_string(),
                git(root, &["show", &format!("{ref_}:{path}")])?,
            ));
        }
    }
    Some(out)
}

/// The carried shas in an observe's input: the bare map, or its `seen` beside carried topics.
fn asked_seen(input: &str) -> BTreeMap<String, String> {
    let mut asked: serde_json::Value = serde_json::from_str(input).unwrap_or_default();
    if watch_topics::carries(input) {
        asked = asked["seen"].take();
    }
    serde_json::from_value(asked).unwrap_or_default()
}

/// `watch.ci_spill.observe`, which the git program runs: every registered repo whose checkout
/// exists, its landing ref and sha, and its workflows when the sha differs from `input`'s carried
/// `seen`.
pub fn observe(repo_map: &std::path::Path, home_repo: &str, input: &str) -> Result<String, String> {
    let seen = asked_seen(input);
    let home = spira_config::resolve::locate_home_for_process().unwrap_or_default();
    let map = std::fs::read_to_string(repo_map).ok();
    let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), home_repo.to_string())]);
    let reg = Registry::new(map.as_deref(), &env, &home);
    let mut repos = vec![];
    for name in reg.names() {
        let Some(root) = reg.root(&name).filter(|r| std::path::Path::new(r).exists()) else {
            continue;
        };
        let Some(ref_) = spira_config::repos::landref(&reg, &name) else {
            repos.push(Repo {
                name,
                ..Repo::default()
            });
            continue;
        };
        let sha =
            spira_config::git_refs::sha_of(std::path::Path::new(&root), &ref_).or_else(|| {
                git(&root, &["rev-parse", &ref_])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        let workflows = if sha.is_some() && sha.as_ref() == seen.get(&name) {
            None
        } else {
            workflows(&root, &ref_)
        };
        repos.push(Repo {
            name,
            ref_: Some(ref_),
            sha,
            workflows,
        });
    }
    serde_json::to_string(&Snapshot { repos }).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tlkbzg6)]
    #[test]
    fn the_seen_shas_are_read_from_a_bare_map_and_garbage_asks_for_everything() {
        assert_eq!(
            asked_seen(r#"{"r1":"s1"}"#),
            BTreeMap::from([("r1".to_string(), "s1".to_string())])
        );
        assert!(asked_seen("not json").is_empty());
        assert!(asked_seen("").is_empty());
    }
}
