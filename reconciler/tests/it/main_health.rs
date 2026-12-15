// `main-health:lint` while local/main is ahead of the active release, against a real repository.
// Every date is fixed: the commits', the reflog's and the pass's clock.

use reconciler::{observe_main_health_since, Config, MainHealth, Seams, MAIN_REF};
use reconciler_engine::core::RawStatus;
use std::path::PathBuf;
use testkit::{git, git_at, TempDir};

const GRACE: u64 = 1800;
const COMMITTED: u64 = 1_000_000_000;
const LANDED: u64 = 1_000_100_000;

struct Fixture {
    dir: TempDir,
    repo: PathBuf,
    release: String,
    ships: bool,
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
        Fixture {
            dir,
            repo,
            release,
            ships: true,
        }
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

    fn health_at(&self, now: u64) -> MainHealth {
        let path = |rel: &str| self.dir.path().join(rel).to_string_lossy().into_owned();
        let get = |key: &str| -> Result<String, String> {
            Ok(match key {
                "SPIRA_MAIL" => path("mail"),
                "SPIRA_QUEUE_DIR" => path("queue"),
                "SPIRA_REPO_MAP" => path("fixture.repos"),
                "SPIRA_RELEASES" => path("releases"),
                "SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS" => GRACE.to_string(),
                "SPIRA_HOME_REPO_SHIPS_RELEASE" => self.ships.to_string(),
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
        observe_main_health_since(&cfg)
    }

    fn lint_at(&self, now: u64) -> RawStatus {
        self.health_at(now)
            .checks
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

#[test_id(tyd2m6w)]
#[test]
fn the_read_reports_when_main_began_leading_the_release_and_0_once_they_are_equal() {
    let f = Fixture::new();
    assert_eq!(f.health_at(LANDED).ahead_since, Some(0));
    f.land(COMMITTED + 100, LANDED);
    assert_eq!(f.health_at(LANDED + GRACE + 1).ahead_since, Some(LANDED));
    std::fs::remove_dir_all(f.repo.join(".git/logs")).unwrap();
    assert_eq!(f.health_at(LANDED + 60).ahead_since, None);
}

fn a_release_lag_is_read_nowhere(f: &Fixture, now: u64) {
    let health = f.health_at(now);
    assert_eq!(health.ahead_since, Some(0));
    for c in &health.checks {
        match &c.raw {
            RawStatus::Deliberate { reason } => {
                assert!(!reason.contains("pending activation"), "{reason}")
            }
            RawStatus::Gap { desired, .. } => {
                assert!(
                    !desired.contains("the active release contains"),
                    "{desired}"
                )
            }
            _ => {}
        }
    }
}

#[test_id(tjrwh01)]
#[test]
fn a_home_repository_that_ships_no_release_is_judged_whatever_the_active_release_holds() {
    let mut f = Fixture::new();
    f.ships = false;
    f.land(COMMITTED + 100, LANDED);
    a_release_lag_is_read_nowhere(&f, LANDED + GRACE + 1);
    a_release_lag_is_read_nowhere(&f, LANDED + 60);
}
