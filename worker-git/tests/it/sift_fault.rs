// A failed git step of sift's through the engine: the sift row asks for it to be recorded, and the
// program the host starts writes git's words on the item in the store it is configured with.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use testkit::filing_store::FilingStore;

use ::sift as sift_crate;
use worker_git::sift;

use super::{asked, drive, World, HOME_REPO, OTHER_TASK, WORKER};

const WHY: &str = "git fetch base exited 128: fatal: the remote end hung up";

/// A served store that takes notes, holding one submitted item.
struct Fixture {
    store: FilingStore,
    id: String,
    socket: PathBuf,
    world: World,
    run: PathBuf,
}

fn fixture() -> Fixture {
    let root = testkit::TempDir::new("git-sift-fault");
    let store = FilingStore::serving("git-sift-fault", &[]);
    let socket = store.dir().join("lc.sock");
    let said = store.ok(&[
        "content",
        "create",
        "Screened",
        "--silent",
        "-l",
        "repo:demo",
    ]);
    let id = said.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            ("SPIRA_LC_SOCKET", &socket.to_string_lossy()),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    Fixture {
        store,
        id,
        socket,
        world: World { root, toml },
        run,
    }
}

/// A screened repository with one submitted bead whose base fetch failed.
fn unfetched(id: &str, now_ms: u64) -> String {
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
        unsettled: true,
        git: sift::Faults {
            repo: HOME_REPO.into(),
            faults: vec![sift::Fault {
                id: id.into(),
                tip: "tip1".into(),
                why: WHY.into(),
            }],
            live: vec![id.into()],
            ..sift::Faults::default()
        },
        ..sift::Repo::default()
    };
    serde_json::to_string(&sift::Snapshot {
        repos: [(HOME_REPO.to_string(), repo)].into(),
    })
    .unwrap()
}

fn fault_asked(f: &Fixture, running: bool) -> super::Said {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let once: BTreeMap<String, String> =
        [(sift::OBSERVE.to_string(), unfetched(&f.id, now_ms))].into();
    drive(
        &f.world,
        running,
        &[sift::NAME, OTHER_TASK],
        once,
        &mut |_| vec![],
    )
}

#[test_id(tr379lm)]
#[test]
fn sift_writes_a_failed_git_step_on_its_item_through_the_running_program_and_fails_naming_it_when_it_is_not_running(
) {
    let f = fixture();
    let said = fault_asked(&f, true);
    let answer = asked(&said, sift::FAULT)
        .first()
        .map(|(_, _, r)| r.clone())
        .unwrap_or_else(|| panic!("{said:#?}"));
    assert_eq!(answer, Ok(format!("recorded {HOME_REPO}")), "{said:#?}");
    let item = f.store.ok(&["plan", "items", "--full", "--ids", &f.id]);
    assert!(item.contains("the remote end hung up"), "{item}");
    assert!(sift_crate::Ledger::new(&f.run).has(&f.id));

    let f = fixture();
    let said = fault_asked(&f, false);
    let why = asked(&said, sift::FAULT)
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"))
        .clone();
    assert!(why.contains(WORKER), "{why}");
    let failed_at = said.iter().position(|(n, _, _)| n == sift::FAULT).unwrap();
    assert!(
        said[failed_at..]
            .iter()
            .any(|(n, _, _)| n == runtime_watchers::checks::wake_audit::READS),
        "the other task's row still ran after the failure: {said:#?}"
    );
}

#[test_id(t6w1jdr)]
#[test]
fn a_base_that_cannot_be_fetched_stops_the_item_after_two_tries_and_tells_the_concierge_once() {
    let f = fixture();
    let root = f.world.root.path();
    let repo = root.join(HOME_REPO);
    testkit::git(root, &["init", "-q", "-b", "main", HOME_REPO]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    testkit::git(&repo, &["branch", &format!("spira/{}", f.id)]);
    let tip = testkit::git(&repo, &["rev-parse", "HEAD"]);
    testkit::git(&repo, &["update-ref", "refs/remotes/origin/main", &tip]);
    let gone = root.join("gone.git");
    testkit::git(&repo, &["remote", "add", "origin", &gone.to_string_lossy()]);
    let map = root.join("sift.repos");
    std::fs::write(
        &map,
        format!("{HOME_REPO}|{}|queue|origin/main||\n", repo.display()),
    )
    .unwrap();
    let env = [("SPIRA_REPO_MAP", map.to_string_lossy().into_owned())]
        .map(|(k, v)| (k.to_string(), v))
        .into();
    let reg = spira_config::repos::Registry::from_registry_env(env, root).0;
    let lc = spira_store::lc_call::LcClient::socket(&f.socket);
    let views = store_view::Projection::new(
        lc.clone(),
        std::time::Duration::from_secs(60),
        Arc::new(std::time::Instant::now),
    );
    let refs = spira_pub::refs::RefBus::off();
    let observe = || {
        let reads = sift::Reads {
            lc: &lc,
            views: &views,
            reg: &reg,
            wiki: "",
            identity_projects: "",
            run: f.run.clone(),
            git_name: "pinned".into(),
            git_email: "pinned@spira.invalid".into(),
            refs: &refs,
            pool: vec![serde_json::json!({
                "bead_id": f.id, "state": "SUBMITTED", "tip": tip, "repo": HOME_REPO,
            })],
            now_ms: 1_000,
        };
        sift::observe_repo(&reads, HOME_REPO, false).unwrap()
    };
    let ports = sift::Ports {
        lc_socket: &f.socket,
        run_dir: &f.run,
        refs: &refs,
    };
    let mut mail = Vec::new();
    for pass in 1..=2 {
        let seen = observe();
        assert_eq!(seen.git.faults.len(), 1, "pass {pass}: {seen:?}");
        let why = &seen.git.faults[0].why;
        assert!(
            why.contains("does not appear to be a git repository"),
            "{why}"
        );
        let input = serde_json::to_string(&seen.git).unwrap();
        sift::fault(&ports, &input, 10_000, &mut |subject, _| {
            mail.push(subject.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(mail.len(), pass - 1, "{mail:?}");
    }
    let stopped = observe();
    assert!(
        stopped.git.faults.is_empty() && !stopped.git.owed,
        "{stopped:?}"
    );
    assert!(mail[0].contains(&f.id), "{mail:?}");
}
