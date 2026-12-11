//! `hel.sweep` fetches a repository's remote for a cause: its first observe in the process, or a
//! `pull_request` delivery naming it since. Any other observe judges the remote-tracking ref as it stands.

#[macro_use]
extern crate spira_test_id;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use testkit::TempDir;
use worker_housekeeping::hel_sweep::{observe, Pinned};

const SLUG: &str = "acme/widgets";

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

struct Rig {
    dir: TempDir,
    _env: testkit::EnvGuard,
}

impl Rig {
    fn new(tag: &str) -> Rig {
        let dir = TempDir::new(tag);
        let global = dir.path().join("gitconfig");
        let _env = testkit::env(&[("GIT_CONFIG_GLOBAL", Some(global.to_str().unwrap()))]);
        let (bare, work) = (dir.path().join("remote.git"), dir.path().join("work"));
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let url = format!("https://github.com/{SLUG}.git");
        git(&work, &["remote", "add", "origin", &url]);
        let rewrite = format!("url.{}.insteadOf", bare.display());
        git(dir.path(), &["config", "--global", &rewrite, &url]);
        git(&work, &["push", "-q", "origin", "main"]);
        git(&work, &["fetch", "-q", "origin"]);
        git(&work, &["branch", "spira/sp-x"]);
        Rig { dir, _env }
    }

    fn work(&self) -> std::path::PathBuf {
        self.dir.path().join("work")
    }

    fn tracking(&self) -> String {
        git(&self.work(), &["rev-parse", "refs/remotes/origin/main"])
    }

    fn advance_remote(&self) -> String {
        let other = self.dir.path().join("other");
        if !other.exists() {
            git(
                self.dir.path(),
                &[
                    "clone",
                    "-q",
                    &self.dir.path().join("remote.git").display().to_string(),
                    "other",
                ],
            );
        }
        git(&other, &["commit", "-q", "--allow-empty", "-m", "more"]);
        git(&other, &["push", "-q", "origin", "main"]);
        git(&other, &["rev-parse", "HEAD"])
    }

    fn observe(&self, pulled: &[&str]) {
        let work = self.work();
        let map = format!("widgets | {} | pr | origin/main | |\n", work.display());
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), "widgets".to_string())]);
        let registry = spira_config::repos::Registry::new(Some(&map), &env, self.dir.path());
        let real = hel::real::Real::minimal(
            self.dir.path().to_path_buf(),
            self.dir.path().join("run"),
            None,
        )
        .with_registry(registry);
        let lc = spira_store::lc_call::LcClient::socket(self.dir.path().join("no-store.sock"));
        let pinned = Pinned {
            submitted_label: "SUBMITTED".into(),
            gh: "gh".into(),
            gh_timeout: "5".into(),
            pace: Duration::ZERO,
        };
        let input = serde_json::json!({ "repo": "", "cursors": {}, "pulled": pulled }).to_string();
        // The store is not there, so the answer is its failure; the fetch comes before it.
        let _ = observe(
            &real,
            &lc,
            &spira_pub::refs::RefBus::off(),
            &pinned,
            &input,
            None,
        );
    }
}

#[test_id(tf3k9aa)]
#[test]
fn an_observe_with_no_delivery_since_the_first_fetches_nothing() {
    let rig = Rig::new("hel-fetch-quiet");
    let before = rig.tracking();
    rig.observe(&[]);
    let moved = rig.advance_remote();
    rig.observe(&[]);
    assert_eq!(
        rig.tracking(),
        before,
        "the remote moved to {moved}; nothing caused a fetch"
    );
}

#[test_id(tf3k9ab)]
#[test]
fn the_first_observe_of_a_repository_in_the_process_fetches_it() {
    let rig = Rig::new("hel-fetch-first");
    let moved = rig.advance_remote();
    rig.observe(&[]);
    assert_eq!(rig.tracking(), moved);
}

#[test_id(tf3k9ac)]
#[test]
fn a_pull_request_delivery_for_the_repository_fetches_it() {
    let rig = Rig::new("hel-fetch-delivered");
    rig.observe(&[]);
    let moved = rig.advance_remote();
    rig.observe(&[SLUG]);
    assert_eq!(rig.tracking(), moved);
}

#[test_id(tf3k9ad)]
#[test]
fn a_pull_request_delivery_for_another_repository_fetches_nothing() {
    let rig = Rig::new("hel-fetch-other");
    rig.observe(&[]);
    let before = rig.tracking();
    rig.advance_remote();
    rig.observe(&["acme/gadgets"]);
    assert_eq!(rig.tracking(), before);
}
