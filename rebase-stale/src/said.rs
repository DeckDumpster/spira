//! Saying on `ref/<repo>/<refname>` what a rebase moved.

use std::path::Path;

use spira_pub::refs::RefBus;

/// `act`, which may move the bead's branch. It is run detached, so nothing else is there to say so.
pub fn said<T>(refs: &RefBus, repo: &str, path: &Path, id: &str, act: impl FnOnce() -> T) -> T {
    let refname = format!("refs/heads/spira/{id}");
    refs.around(
        repo,
        &refname,
        || spira_config::git_refs::sha_of(path, &refname),
        act,
    )
}

#[cfg(all(test, feature = "integration"))]
mod tests {
    use super::*;

    #[test_id(tmszpeg)]
    #[test]
    fn a_rebase_that_moved_the_beads_branch_publishes_it_retained() {
        let broker = testkit::broker::Broker::up();
        let socket = broker.socket().to_path_buf();
        let refs = RefBus::with(move || {
            let mut options = spira_pub::Options::new(
                &socket,
                std::sync::Arc::new(ports::VirtualClock::new(0)),
                Box::new(ports::SeededRng::new(1)),
            );
            options.connect_deadline = std::time::Duration::from_secs(3600);
            spira_pub::Publisher::with("rebase-stale-refs", options)
        });
        let repo = testkit::TempDir::new("said");
        let heads = repo.path().join(".git/refs/heads/spira");
        std::fs::create_dir_all(&heads).unwrap();
        let (old, new) = ("1".repeat(40), "2".repeat(40));
        std::fs::write(heads.join("sp-a"), &old).unwrap();

        said(&refs, "spira", repo.path(), "sp-a", || {
            std::fs::write(heads.join("sp-a"), &new).unwrap()
        });
        drop(refs);

        let held: Vec<serde_json::Value> = broker
            .retained("ref/spira/refs/heads/spira/sp-a")
            .iter()
            .map(|(_, p)| serde_json::from_str(p).unwrap())
            .collect();
        assert_eq!(
            held,
            [
                serde_json::json!({"repo": "spira", "ref": "refs/heads/spira/sp-a", "old": old, "new": new})
            ]
        );
    }
}
