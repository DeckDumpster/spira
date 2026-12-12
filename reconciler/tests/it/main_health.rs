// `main-health:lint` while local/main is ahead of the active release, against a real repository.
// Every date is fixed: the commits', the reflog's and the pass's clock.

use reconciler::{observe_main_health, Config, Seams, MAIN_REF};
use reconciler_engine::core::RawStatus;
use std::path::{Path, PathBuf};
use testkit::{git, TempDir};

const GRACE: u64 = 1800;
const COMMITTED: u64 = 1_000_000_000;
const LANDED: u64 = 1_000_100_000;

/// git with the committer date, which is also the date of the reflog entry, at `at`.
fn git_at(dir: &Path, at: u64, args: &[&str]) -> String {
    let out = spira_config::bounded::bounded("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .env("GIT_COMMITTER_DATE", format!("@{at} +0000"))
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fixture {
    dir: TempDir,
    repo: PathBuf,
    release: String,
}

impl Fixture {
    /// local/main and the active release both at one commit.
    fn new() -> Fixture {
        let dir = TempDir::new("main-health-lag");
        let repo = dir.mkdir("spira");
        git(&repo, &["init", "-q", "-b", "work"]);
        git(&repo, &["config", "core.logAllRefUpdates", "true"]);
        let tree = git(&repo, &["write-tree"]);
        let release = git_at(&repo, COMMITTED, &["commit-tree", &tree, "-m", "released"]);
        git_at(
            &repo,
            COMMITTED,
            &["update-ref", "refs/heads/local/main", &release],
        );
        let releases = dir.mkdir("releases");
        std::fs::create_dir(releases.join(&release)).unwrap();
        std::os::unix::fs::symlink(releases.join(&release), releases.join("current")).unwrap();
        spira_config::process::fixture_repo_map(dir.path(), &["spira"]);
        dir.mkdir("run");
        Fixture { dir, repo, release }
    }

    /// A commit made at `committed` that local/main moves to at `landed`.
    fn land(&self, committed: u64, landed: u64) {
        let tree = git(&self.repo, &["write-tree"]);
        let tip = git(&self.repo, &["rev-parse", MAIN_REF]);
        let next = git_at(
            &self.repo,
            committed,
            &["commit-tree", &tree, "-p", &tip, "-m", "landed"],
        );
        git_at(
            &self.repo,
            landed,
            &["update-ref", "refs/heads/local/main", &next],
        );
    }

    fn lint_at(&self, now: u64) -> RawStatus {
        let path = |rel: &str| self.dir.path().join(rel).to_string_lossy().into_owned();
        let get = |key: &str| -> Result<String, String> {
            Ok(match key {
                "SPIRA_MAIL" => path("mail"),
                "SPIRA_QUEUE_DIR" => path("queue"),
                "SPIRA_REPO_MAP" => path("fixture.repos"),
                "SPIRA_RELEASES" => path("releases"),
                "SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS" => GRACE.to_string(),
                "SPIRA_RECONCILER_GRACE_SECS"
                | "SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS"
                | "SPIRA_HOLD_DIAGNOSIS_DEADLINE_SECS" => "30".into(),
                _ => String::new(),
            })
        };
        let cfg = Config::from_lookup(
            &get,
            Seams::bare(),
            self.dir.path().join("run"),
            path(&format!("releases/{}/spira", self.release)),
            now,
            String::new(),
        )
        .unwrap();
        observe_main_health(&cfg)
            .into_iter()
            .find(|c| c.key == "main-health:lint")
            .expect("a lint check while main is ahead of the release")
            .raw
    }
}

fn gap_observed(raw: RawStatus) -> String {
    match raw {
        RawStatus::Gap { observed, .. } => observed,
        other => panic!("want a gap, got {other:?}"),
    }
}

#[test_id(tkh4ifm)]
#[test]
fn an_old_commit_that_has_just_landed_is_pending_activation() {
    let f = Fixture::new();
    f.land(COMMITTED + 100, LANDED);
    let raw = f.lint_at(LANDED + 60);
    assert!(matches!(raw, RawStatus::Deliberate { .. }), "{raw:?}");
}

#[test_id(tgqwjig)]
#[test]
fn activation_lags_once_the_grace_has_passed_since_the_landing() {
    let f = Fixture::new();
    f.land(COMMITTED + 100, LANDED);
    let observed = gap_observed(f.lint_at(LANDED + GRACE + 1));
    assert!(observed.contains("lagged 1801s"), "{observed}");
}

#[test_id(tbsphtv)]
#[test]
fn a_later_landing_does_not_restart_the_grace() {
    let f = Fixture::new();
    f.land(COMMITTED + 100, LANDED);
    f.land(COMMITTED + 200, LANDED + GRACE);
    let observed = gap_observed(f.lint_at(LANDED + GRACE + 1));
    assert!(observed.contains("lagged 1801s"), "{observed}");
}

#[test_id(tzymabx)]
#[test]
fn a_landing_ref_with_no_reflog_cannot_date_the_lag() {
    let f = Fixture::new();
    f.land(COMMITTED + 100, LANDED);
    std::fs::remove_dir_all(f.repo.join(".git/logs")).unwrap();
    let raw = f.lint_at(LANDED + 60);
    assert!(matches!(raw, RawStatus::Unobservable { .. }), "{raw:?}");
}
