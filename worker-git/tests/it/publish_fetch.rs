// The publish task's observe through the running program, on a `queue.local` repo whose forge
// remote cannot be fetched: what it says about the fetch the publish task counts failures by.

use deciders::publish::{Observed, Repo, OBSERVE};
use runtime::EffectSpec;

use super::{hosted, World};

const REPO: &str = "fixture-home";

fn unfetchable() -> World {
    let root = testkit::TempDir::new("git-publish-fetch");
    let run = root.path().join("run");
    let repos = root.path().join("repos");
    let checkout = repos.join(REPO);
    for d in [&run, &repos] {
        std::fs::create_dir_all(d).unwrap();
    }
    testkit::git(
        root.path(),
        &["init", "-q", "--bare", "-b", "main", "remote.git"],
    );
    let remote = root.path().join("remote.git");
    testkit::git(&repos, &["clone", "-q", &remote.to_string_lossy(), REPO]);
    testkit::git(&checkout, &["checkout", "-q", "-b", "local/main"]);
    testkit::git(
        &checkout,
        &["commit", "-q", "--allow-empty", "-m", "spira: land sp-a"],
    );
    testkit::git(&checkout, &["push", "-q", "origin", "local/main:main"]);
    testkit::git(
        &checkout,
        &["commit", "-q", "--allow-empty", "-m", "spira: land sp-b"],
    );
    let gone = root.path().join("gone.git");
    testkit::git(
        &checkout,
        &["remote", "set-url", "origin", &gone.to_string_lossy()],
    );
    let map = root.path().join("publish.repos");
    std::fs::write(
        &map,
        format!("{REPO}|{}|queue.local|local/main||\n", checkout.display()),
    )
    .unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            (
                "SPIRA_QUEUE_DIR",
                &root.path().join("queue").to_string_lossy(),
            ),
            (
                "SPIRA_LC_SOCKET",
                &root.path().join("no-store.sock").to_string_lossy(),
            ),
            ("SPIRA_REPO_MAP", &map.to_string_lossy()),
            ("SPIRA_HOME_REPO", REPO),
            ("SPIRA_CERTIFY_PAR", "1"),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    let mut text = std::fs::read_to_string(&toml).unwrap();
    text.push_str(&format!(
        "\n[publish.{REPO}]\nmode = \"push\"\nremote = \"origin\"\nbranch = \"main\"\n"
    ));
    std::fs::write(&toml, text).unwrap();
    World { root, toml }
}

fn observe(program: &runtime_host::programs::Hosted, read: bool) -> Repo {
    let input = serde_json::json!({ "read": read }).to_string();
    let body = runtime_host::programs::ask(
        Some(program),
        &EffectSpec::keyed(OBSERVE, OBSERVE, input, 60_000),
    )
    .expect("the observe answers");
    let mut seen: Observed = serde_json::from_str(&body).expect("a typed answer");
    seen.snapshot.repos.remove(REPO).expect("the repo is read")
}

#[test_id(titu4n4)]
#[test]
fn a_failed_fetch_says_when_it_began_and_which_runtime_ran_it_and_a_kept_read_repeats_both() {
    let w = unfetchable();
    let before = spira_config::vtime::now_epoch();
    let program = hosted(&w, true);
    let first = observe(&program, true);
    assert!(first.fetch_error.is_some(), "{first:?}");
    let began = first.fetch_began.expect("a begin stamp");
    assert!(
        before <= began && began <= first.observed_at,
        "{before} {first:?}"
    );
    let me = std::process::id();
    let parent = format!("{me}.{}", round_vm::procs::start_time(me).unwrap());
    assert_eq!(first.fetch_process, parent, "the program's parent");
    assert!(!first.fetch_in_activation);

    let kept = observe(&program, false);
    assert!(kept.kept, "{kept:?}");
    assert_eq!(kept.fetch_began, Some(began));
    assert_eq!(kept.fetch_process, first.fetch_process);

    // The runtime starts a second instance for a probe that finds the first busy, and keeps
    // only one of them.
    let second = observe(&hosted(&w, true), true);
    assert_eq!(second.fetch_process, parent);
}

#[test_id(tpwp448)]
#[test]
fn a_fetch_that_fails_while_a_release_is_activating_says_so_and_one_long_after_does_not() {
    use release::machine::ReleaseState::{Accepted, Cut, Published};
    let w = unfetchable();
    let mut old = release::machine::Release::new(&"b".repeat(40));
    for to in [Cut, Accepted, Published] {
        old.record(to, "test", 1).unwrap();
    }
    release::machine::save(&w.root.path().join("run/release"), &old).unwrap();
    let seen = observe(&hosted(&w, true), true);
    assert!(seen.fetch_error.is_some(), "{seen:?}");
    assert!(!seen.fetch_in_activation, "{seen:?}");

    release::machine::enter(
        &w.root.path().join("run/release"),
        &"a".repeat(40),
        release::machine::ReleaseState::Published,
        "test",
    )
    .unwrap();
    let seen = observe(&hosted(&w, true), true);
    assert!(seen.fetch_error.is_some(), "{seen:?}");
    assert!(seen.fetch_in_activation, "{seen:?}");
}
