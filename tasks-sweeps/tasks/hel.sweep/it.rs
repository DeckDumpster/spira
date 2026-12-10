//! `hel.sweep` through the scheduler's own call path: its row as the host composes it, the engine
//! fetching the store read it declares from a served `spira-lc` store, and the observe of git,
//! the pidfiles and the forge answered by a double.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_sweeps::hel_sweep as hs;
use testkit::lc_store::LcStore;

/// The host's settings: each key the row declares, the budget a number of seconds.
struct Pins(BTreeMap<String, String>);

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.0
    }
    fn run_dir(&self) -> &Path {
        Path::new("run")
    }
    fn queue_dir(&self) -> &Path {
        Path::new("queue")
    }
    fn repo_map(&self) -> &Path {
        Path::new("repos.json")
    }
    fn wiki(&self) -> &Path {
        Path::new("wiki")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

/// A host the row is built for; this test runs none of its runners.
struct Nowhere;

impl tasks_sweeps::Host for Nowhere {
    fn run_dir(&self) -> &Path {
        Path::new("run")
    }
    fn lc_socket(&self) -> &Path {
        Path::new("sock")
    }
    fn held_registry(&self, _: &Path, _: &Path) -> spira_config::repos::Registry {
        unreachable!("no runner is run here")
    }
}

fn pins() -> Pins {
    Pins(
        hs::KEYS
            .iter()
            .map(|k| {
                let v = if *k == hs::BUDGET_KEY { "900" } else { "x" };
                (k.to_string(), v.to_string())
            })
            .collect(),
    )
}

/// The observe: one repository with one branch whose content is on the base.
fn observed(_input: &str) -> Result<String, String> {
    let snap = hs::Snapshot {
        repo: "spira".into(),
        base: hs::Base {
            landref: "main".into(),
            sha: "base0".into(),
            ..hs::Base::default()
        },
        branches: vec![hs::Branch {
            id: "sp-one".into(),
            br: "spira/sp-one".into(),
            tip: "abc".into(),
            content_on_base: true,
            ..hs::Branch::default()
        }],
        rows: [("sp-one".to_string(), "SUBMITTED".to_string())].into(),
        ..hs::Snapshot::default()
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[test_id(teg1i6o)]
#[test]
fn a_turn_whose_observe_finds_a_branch_on_the_base_asks_to_send_it_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("hel-sweep-it");
    store.ok(&[
        "create-bead",
        "sp-one",
        "--repo",
        "spira",
        "--submitted-tip",
        "abc",
    ]);
    let mut rig = TaskRig::new(1, (hs::Row::<Pins, Nowhere>::TASK.build)(&pins()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(hs::OBSERVE, observed)
        .double(hs::SEND, |_| Ok("started".into()));
    let (_, stream, tick) = hs::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        &asked[..asked.len().min(2)],
        [hs::OBSERVE, hs::SEND],
        "{asked:?}"
    );
    let leg: hs::Send = serde_json::from_str(&rig.requested()[1].input).unwrap();
    assert_eq!((leg.id.as_str(), leg.tip.as_str()), ("sp-one", "abc"));
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get(hs::NAME).is_some(),
        "no read recorded under {}: {read}",
        hs::NAME
    );
}

#[test_id(t3u5f0c)]
#[test]
fn the_prune_answers_a_cursor_unwalked_only_while_a_branch_of_the_checkout_sorts_after_it() {
    let repo = testkit::TempDir::new("hel-sweep-unwalked");
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    for br in ["spira/sp-a", "spira/sp-c"] {
        testkit::git(&repo, &["branch", br]);
    }
    assert!(hs::unwalked(&repo, "spira/sp-b"));
    assert!(!hs::unwalked(&repo, "spira/sp-c"));
    assert!(!hs::unwalked(&repo, ""));
}
