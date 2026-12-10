// watch.ci_spill through the engine: its row asks for the workflows at each repository's landing
// ref, and the program the host starts reads them from a fixture checkout whose one workflow has a
// provision step with no spill.

use tasks_alert::watch_ci_spill::{self as ci_spill, WatchCiSpill};

use super::{asked, drive_with, World, HOME_REPO, OTHER_TASK, WORKER};

const WORKFLOW: &str = ".github/workflows/w.yml";

/// A checkout of the home repo whose `main` holds one workflow, its `uses` line the fourth.
fn fixture() -> (World, std::path::PathBuf) {
    let root = testkit::TempDir::new("git-ci-spill");
    let checkout = root.path().join("repos").join(HOME_REPO);
    std::fs::create_dir_all(checkout.join(".github/workflows")).unwrap();
    std::fs::write(
        checkout.join(WORKFLOW),
        "jobs:\n  b:\n    steps:\n      - uses: o/provision@v1\n        with:\n          size: big\n",
    )
    .unwrap();
    testkit::git(&checkout, &["init", "-q", "-b", "main"]);
    testkit::git(&checkout, &["add", "."]);
    testkit::git(&checkout, &["commit", "-q", "-m", "workflow"]);
    let map = root.path().join("ci-spill.repos");
    std::fs::write(
        &map,
        format!("{HOME_REPO}|{}|queue.local|main\n", checkout.display()),
    )
    .unwrap();
    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            (
                "SPIRA_LC_SOCKET",
                &root.path().join("no-store.sock").to_string_lossy(),
            ),
            ("SPIRA_REPO_MAP", &map.to_string_lossy()),
            ("SPIRA_HOME_REPO", HOME_REPO),
            ("SPIRA_CERTIFY_PAR", "1"),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    (World { root, toml }, map)
}

fn observed(running: bool) -> super::Said {
    let (w, map) = fixture();
    let row = WatchCiSpill::new(ci_spill::Config {
        repo_map: map.to_string_lossy().into_owned(),
    })
    .registration();
    let mut booted = false;
    drive_with(
        &w,
        running,
        &[OTHER_TASK],
        vec![row],
        Default::default(),
        &mut |_| {
            if std::mem::replace(&mut booted, true) {
                return vec![];
            }
            let (key, stream, tick) = WatchCiSpill::boot();
            vec![runtime::host::Submit::new(key, stream, tick)]
        },
    )
}

/// Every condition line the row asked to publish.
fn published(said: &super::Said) -> Vec<String> {
    asked(said, task_kernel::answers::WATCH_PUBLISH)
        .iter()
        .flat_map(|(_, input, _)| {
            input
                .split("CI SPILL: ")
                .skip(1)
                .map(|l| l.split('"').next().unwrap_or_default().to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test_id(t5reufy)]
#[test]
fn ci_spill_finds_a_provision_step_with_no_spill_through_the_running_program_and_fails_naming_it_when_it_is_not_running(
) {
    let said = observed(true);
    assert!(
        asked(&said, ci_spill::OBSERVE)
            .first()
            .is_some_and(|(_, _, r)| r.is_ok()),
        "{said:#?}"
    );
    let found = published(&said);
    assert_eq!(found.len(), 1, "{said:#?}");
    assert!(
        found[0].contains(&format!(
            "{HOME_REPO}:{WORKFLOW}:4: provision has no spill: input"
        )),
        "{found:?}"
    );

    let said = observed(false);
    let why = asked(&said, ci_spill::OBSERVE)
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"))
        .clone();
    assert!(why.contains(WORKER), "{why}");
    assert!(published(&said).is_empty(), "{said:#?}");
    let failed_at = said
        .iter()
        .position(|(n, _, _)| n == ci_spill::OBSERVE)
        .unwrap();
    assert!(
        said[failed_at..]
            .iter()
            .any(|(n, _, _)| n == runtime::heartbeat::PING),
        "the other task's row still ran after the failure: {said:#?}"
    );
}
