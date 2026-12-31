// covers: incident/src/run.rs incident/src/real.rs
//! A reconciler incident's owner against the served store and its write contract.
#[macro_use]
extern crate spira_test_id;

use incident::ports::{Bd as _, Clock};
use incident::real::{RealBd, RealMailer};
use incident::run::{file_one, FileConfig, FileOutcome};
use spira_store::lc_call::LcClient;
use testkit::filing_store::FilingStore;

const SCOPE: &str = "spira";
const OWNER: &str = "rc-probe";

struct FixedClock;
impl Clock for FixedClock {
    fn now(&self) -> i64 {
        1_900_000_000
    }
}

#[test_id(tw3kp9s)]
#[test]
fn a_new_incident_and_an_open_one_without_its_owner_both_end_claimable_by_root_cause() {
    let store = FilingStore::serving(
        "incident-owner",
        &[
            ("SPIRA_HOME_REPO", "demo"),
            ("SPIRA_SCOPE_LABEL", SCOPE),
            ("SPIRA_ROOT_CAUSE_LABEL", OWNER),
        ],
    );
    let _env = testkit::env(&[(
        "SPIRA_TOML",
        store
            .command(std::path::Path::new("true"))
            .get_envs()
            .find(|(k, _)| *k == "SPIRA_TOML")
            .and_then(|(_, v)| v)
            .and_then(|v| v.to_str()),
    )]);
    let bd = RealBd {
        lc: Some(LcClient::socket(store.socket())),
    };
    let known = vec!["demo".to_string()];
    let cfg = FileConfig {
        db: "db",
        kind: "bug",
        priority: "2",
        actor: None,
        cause: "unrecorded",
        fenrir_at: 5,
        fenrir_exempt: false,
        watcher_interval_s: 1800,
        dedup_lookback_days: 7,
        repo_declared: None,
        delivers_pref: None,
        plan_labels: None,
        sop_ledger: "",
        spira_run: "",
        home_repo: "demo",
        known_repos: &known,
        ask_label: "needs-operator", // literal-ok: test fixture
        incident_label: "incident",
        skuld_label: "draft",
        express: false,
        provenance: "",
        retired_keys: &[],
        clear_label: None,
        owner_label: Some(OWNER),
    };
    let raise = || {
        let mut log = Vec::new();
        let outcome = file_one(
            &bd,
            &RealMailer,
            &FixedClock,
            &cfg,
            "reconciler:disk",
            "reconciler row disk: full",
            b"payload",
            "spira,incident,repo:demo",
            &mut log,
        );
        match outcome {
            FileOutcome::Filed(id) => id,
            other => panic!("{other:?}: {log:?}"),
        }
    };
    let claimable = |id: &str| {
        let labels = bd.label_list("db", id);
        let shown = store.ok(&["list", "--ids", id]);
        assert!(
            [SCOPE, OWNER].iter().all(|l| labels.iter().any(|x| x == l)) && shown.contains("READY"),
            "{labels:?} {shown}"
        );
    };

    let id = raise();
    claimable(&id);

    store.ok(&["content", "update", &id, "--remove-label", OWNER]);
    assert!(!bd.label_list("db", &id).iter().any(|l| l == OWNER));
    assert_eq!(raise(), id);
    claimable(&id);

    let by_hand = store.run(|| {
        let mut c = store.command(&testkit::bin_exe("spira-lc"));
        c.args(["content", "label", "add", &id, OWNER]);
        c
    });
    let said = String::from_utf8_lossy(&by_hand.stderr);
    assert!(
        !by_hand.status.success() && said.contains("is a partition label"),
        "{said}"
    );
}
