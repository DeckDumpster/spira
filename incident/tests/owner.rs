// covers: incident/src/run.rs incident/src/real.rs
//! Who may claim what the intake files, against the served store and its write contract.
#[macro_use]
extern crate spira_test_id;

use incident::ports::{Bd as _, Clock};
use incident::real::{RealBd, RealMailer};
use incident::run::{file_one, FileConfig, FileOutcome};
use spira_config::runes::Partition;
use spira_config::runes::{partitions, taking};
use spira_store::lc_call::LcClient;
use testkit::filing_store::FilingStore;
use testkit::held_lane::HeldLane;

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
        roster: &|| {
            Ok(vec![Partition {
                name: "root-cause".into(),
                inc: vec![SCOPE.into(), OWNER.into()],
                exc: vec![],
            }])
        },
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

/// `incident <args>` in `lane`'s environment, `labels` standing in for what its filer asks.
fn incident(lane: &HeldLane, args: &[&str], labels: Option<&str>) -> std::process::Output {
    let mut c = lane.command(&testkit::bin_exe("incident"));
    c.args(args)
        .envs(lane.env())
        .stdin(std::process::Stdio::null());
    if let Some(labels) = labels {
        c.env(spira_config::INCIDENT_LABELS_ENV, labels);
    }
    let out = c.output().expect("incident runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test_id(ttdi44m)]
#[test]
fn a_filing_no_rostered_persona_takes_goes_to_skuld_and_one_that_is_taken_keeps_its_labels() {
    let mut lane = HeldLane::serving("routed");
    lane.store.redeclare("SPIRA_SKULD_LABEL", "draft-x");
    let env = lane.env();
    let env: Vec<(&str, Option<&str>)> = env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&env);
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let rostered = partitions(&home, None, "", "").unwrap();
    let spike = spira_config::process::cfg("SPIRA_SPIKE_LABEL").unwrap();
    let filed = |out: &std::process::Output| {
        let said: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let id = said["id"].as_str().expect("an id").to_string();
        let labels = lane.labels(&id);
        (id, taking(&labels, &rostered, ""), labels)
    };

    let out = incident(&lane, &["file", "nobody's"], Some("incident,nobody"));
    let (nobodys, takers, labels) = filed(&out);
    assert_eq!(takers, ["skuld"], "{labels:?}");
    assert!(labels.iter().any(|l| l == "nobody"), "{labels:?}");
    assert!(
        !labels
            .iter()
            .any(|l| l == "incident" || l.starts_with("delivers:")),
        "{labels:?}"
    );
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("no rostered persona takes"), "{said}");

    let out = incident(&lane, &["file", "a spike's"], Some(&spike));
    let (_, takers, labels) = filed(&out);
    assert_eq!(takers, ["spike"], "{labels:?}");
    assert!(!labels.iter().any(|l| l == "draft-x"), "{labels:?}");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("no rostered persona"),
        "{labels:?}"
    );

    incident(&lane, &["systemd", "spira-x.service"], None);
    let beads: Vec<serde_json::Value> = serde_json::from_str(&lane.beads()).unwrap();
    let unit = beads
        .iter()
        .find(|b| b["title"] == "incident: spira-x.service failed")
        .expect("the unit's item");
    let unit = unit["id"].as_str().unwrap();
    let labels = lane.labels(unit);
    assert_eq!(taking(&labels, &rostered, ""), ["skuld"], "{labels:?}");

    let listed = incident(&lane, &["list"], None);
    let listed = String::from_utf8_lossy(&listed.stdout);
    for id in [nobodys.as_str(), unit] {
        assert!(listed.contains(id), "{id}: {listed}");
    }
}
