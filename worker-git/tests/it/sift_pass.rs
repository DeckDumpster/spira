// sift's recorded pass through the engine: the sift row asks to record the pass of a clean
// candidate, and the program the host starts answers it from the store it is configured with.

use std::collections::BTreeMap;

use testkit::lc_store::LcStore;
use worker_git::sift;

use super::{asked, drive, World, HOME_REPO, OTHER_TASK, WORKER};

const ID: &str = "sp-one";

fn world(store: &LcStore) -> World {
    let root = testkit::TempDir::new("git-sift-pass");
    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            ("SPIRA_LC_SOCKET", &store.socket().to_string_lossy()),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    World { root, toml }
}

/// A fetched repository whose one candidate is clean at its branch's tip.
fn clean(now_ms: u64) -> String {
    let repo = sift::Repo {
        rows: vec![sift::PoolRow {
            id: ID.into(),
            state: "SUBMITTED".into(),
            tip: "tip1".into(),
            ..sift::PoolRow::default()
        }],
        branch_tips: [(ID.to_string(), "tip1".to_string())].into(),
        items: [(ID.to_string(), "plain".to_string())].into(),
        candidates: [(
            ID.to_string(),
            sift::Candidate {
                base: "base1".into(),
                patch_id: Some("patch".into()),
                ..sift::Candidate::default()
            },
        )]
        .into(),
        identity_pages: Some(vec![]),
        fetched: true,
        read_at_ms: now_ms,
        ..sift::Repo::default()
    };
    serde_json::to_string(&sift::Snapshot {
        repos: [(HOME_REPO.to_string(), repo)].into(),
    })
    .unwrap()
}

fn pass_asked(w: &World, running: bool) -> super::Said {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let once: BTreeMap<String, String> = [(sift::OBSERVE.to_string(), clean(now_ms))].into();
    drive(w, running, &[sift::NAME, OTHER_TASK], once, &mut |_| vec![])
}

#[test_id(tp2vx9e)]
#[test]
fn sift_records_a_pass_through_the_running_program_and_fails_naming_it_when_it_is_not_running() {
    let store = LcStore::serving("git-sift-pass");
    store.ok(&["create-bead", ID, "--repo", "spira", "--ready"]);
    let w = world(&store);
    let said = pass_asked(&w, true);
    let recorded = asked(&said, sift::RECORD_PASS);
    let answer = recorded
        .first()
        .map(|(_, _, r)| r.clone())
        .unwrap_or_else(|| panic!("{said:#?}"));
    let answer = answer.unwrap_or_else(|e| panic!("the program refused: {e}"));
    assert!(
        answer.contains(ID) && answer.contains("no pass recorded"),
        "the program read the store's row, which is no pass to record: {answer}"
    );

    let w = world(&store);
    let said = pass_asked(&w, false);
    let why = asked(&said, sift::RECORD_PASS)
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"))
        .clone();
    assert!(why.contains(WORKER), "{why}");
    let failed_at = said
        .iter()
        .position(|(n, _, _)| n == sift::RECORD_PASS)
        .unwrap();
    assert!(
        said[failed_at..]
            .iter()
            .any(|(n, _, _)| n == runtime_watchers::checks::wake_audit::READS),
        "the other task's row still ran after the failure: {said:#?}"
    );
}
