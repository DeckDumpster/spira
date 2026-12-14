// sift's base fetch through the engine: the sift row asks to fetch a repository's base, and the
// program the host starts runs the fetch in a fixture checkout whose remote is ahead of it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use worker_git::sift;

use super::{asked, drive, World, HOME_REPO, OTHER_TASK, WORKER};

const TRACKING: &str = "refs/remotes/origin/main";

/// A checkout of a bare remote, which then takes one commit more than the checkout has fetched.
struct Fixture {
    _store: testkit::lc_store::LcStore,
    world: World,
    checkout: PathBuf,
    ahead: String,
}

fn commit(dir: &Path, file: &str) -> String {
    std::fs::write(dir.join(file), file).unwrap();
    testkit::git(dir, &["add", file]);
    testkit::git(dir, &["commit", "-q", "-m", file]);
    testkit::git(dir, &["rev-parse", "HEAD"])
}

fn fixture() -> Fixture {
    let root = testkit::TempDir::new("git-sift-fetch");
    let store = testkit::lc_store::LcStore::serving("git-sift-fetch");
    let remote = root.path().join("remote.git");
    let repos = root.path().join("repos");
    let checkout = repos.join(HOME_REPO);
    let writer = root.path().join("writer");
    std::fs::create_dir_all(&repos).unwrap();
    testkit::git(
        root.path(),
        &["init", "-q", "--bare", "-b", "main", "remote.git"],
    );
    testkit::git(
        root.path(),
        &["clone", "-q", &remote.to_string_lossy(), "writer"],
    );
    testkit::git(&writer, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    commit(&writer, "base");
    testkit::git(&writer, &["push", "-q", "origin", "main"]);
    testkit::git(
        &repos,
        &["clone", "-q", &remote.to_string_lossy(), HOME_REPO],
    );
    let ahead = commit(&writer, "ahead");
    testkit::git(&writer, &["push", "-q", "origin", "main"]);
    let map = root.path().join("sift.repos");
    std::fs::write(
        &map,
        format!("{HOME_REPO}|{}|queue|origin/main\n", checkout.display()),
    )
    .unwrap();
    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            ("SPIRA_LC_SOCKET", &store.socket().to_string_lossy()),
            ("SPIRA_REPO_MAP", &map.to_string_lossy()),
            ("SPIRA_HOME_REPO", HOME_REPO),
            ("SPIRA_CERTIFY_PAR", "1"),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    Fixture {
        _store: store,
        world: World { root, toml },
        checkout,
        ahead,
    }
}

/// A screened repository with one submitted bead at its branch's tip, read before its base was
/// fetched.
fn unfetched(now_ms: u64) -> String {
    let id = "sp-one";
    let repo = sift::Repo {
        rows: vec![sift::PoolRow {
            id: id.into(),
            state: "SUBMITTED".into(),
            tip: "tip1".into(),
            ..sift::PoolRow::default()
        }],
        branch_tips: [(id.to_string(), "tip1".to_string())].into(),
        items: [(id.to_string(), "plain".to_string())].into(),
        read_at_ms: now_ms,
        ..sift::Repo::default()
    };
    serde_json::to_string(&sift::Snapshot {
        repos: [(HOME_REPO.to_string(), repo)].into(),
    })
    .unwrap()
}

fn fetch_asked(f: &Fixture, running: bool) -> super::Said {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let once: BTreeMap<String, String> = [(sift::OBSERVE.to_string(), unfetched(now_ms))].into();
    drive(
        &f.world,
        running,
        &[sift::NAME, OTHER_TASK],
        once,
        &mut |_| vec![],
    )
}

fn tracking(f: &Fixture) -> String {
    testkit::git(&f.checkout, &["rev-parse", TRACKING])
}

#[test_id(tr379lm)]
#[test]
fn sift_fetches_a_base_behind_its_remote_through_the_running_program_and_fails_naming_it_when_it_is_not_running(
) {
    let f = fixture();
    assert_ne!(tracking(&f), f.ahead, "the checkout starts behind");
    let said = fetch_asked(&f, true);
    let fetched = asked(&said, sift::FETCH_BASE);
    assert_eq!(
        fetched
            .first()
            .map(|(_, input, r)| (input.as_str(), r.clone())),
        Some((HOME_REPO, Ok(format!("fetched {HOME_REPO}")))),
        "{said:#?}"
    );
    assert_eq!(tracking(&f), f.ahead, "the base moved to the remote's tip");

    let f = fixture();
    let before = tracking(&f);
    let said = fetch_asked(&f, false);
    let why = asked(&said, sift::FETCH_BASE)
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"))
        .clone();
    assert!(why.contains(WORKER), "{why}");
    assert_eq!(tracking(&f), before, "the ref is unchanged");
    let failed_at = said
        .iter()
        .position(|(n, _, _)| n == sift::FETCH_BASE)
        .unwrap();
    assert!(
        said[failed_at..]
            .iter()
            .any(|(n, _, _)| n == runtime_watchers::checks::wake_audit::READS),
        "the other task's row still ran after the failure: {said:#?}"
    );
}
