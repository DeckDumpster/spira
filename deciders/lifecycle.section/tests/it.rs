//! `lifecycle.section` through the scheduler's own call path: the row composed from its
//! directory's declaration alone, woken by the causes it declares, asking the store to publish as a
//! store call the scheduler runs, and resuming the state the earlier release journaled.

use deciders::lifecycle_section::{CADENCE_KEY, NAME};
use runtime::event::{EventKind, Registration};
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const STATE: &str = "lifecycle.section.state";

fn config() -> Vec<(&'static str, &'static str)> {
    vec![(CADENCE_KEY, "45")]
}

fn row() -> Registration {
    registration_with_row::<deciders::lifecycle_section::Decide>(DECLARATION, ROW, &config()).1
}

fn boot() -> (&'static str, EventKind) {
    let declared = registration_with_row::<deciders::lifecycle_section::Decide>(DECLARATION, ROW, &config()).0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

/// The rig over `store`: a store call runs on the store at its socket, as the scheduler runs it.
fn rig(store: &LcStore) -> TaskRig {
    let socket = store.socket().to_path_buf();
    TaskRig::new(1, row())
        .expect("the row boots")
        .double(STORE_CALL, move |input| {
            runtime::ports::task_scope::as_task(NAME, || store_call(&socket, FETCH_BOUND, input))
        })
}

fn sections(store: &LcStore) -> usize {
    let listed: serde_json::Value =
        serde_json::from_str(&store.ok(&["section", "list"])).expect("the list is json");
    listed["sections"].as_array().map_or(0, Vec::len)
}

fn states(rig: &TaskRig) -> usize {
    rig.journaled().iter().filter(|e| e.kind.tag == STATE).count()
}

#[test_id(tnfcesz)]
#[test]
fn the_directory_alone_declares_what_wakes_the_row_what_it_reads_and_the_one_request_it_asks() {
    let (declared, _) =
        registration_with_row::<deciders::lifecycle_section::Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.lifecycle.section"));
    assert_eq!(declared.wakes, ["lifecycle/"]);
    assert_eq!(declared.reads, ["telemetry/sections/"]);
    assert_eq!(declared.effects, [STORE_CALL]);
    assert_eq!(
        declared.period.map(|p| p.duty),
        Some(task_declaration::Duty::Heartbeat),
        "the section's freshness is a heartbeat"
    );
    assert!(declared.pools.is_empty(), "the store call is the scheduler's own, with its class");
}

#[test_id(t7ts3i6)]
#[test]
fn the_row_is_woken_by_the_cert_pass_and_round_attribution_families_and_the_worlds_state() {
    use decider::Decider;
    type D = deciders::lifecycle_section::Decide;
    assert_eq!(D::TOPICS, ["world/state"]);
    let run = testkit::TempDir::new("section-watch");
    let pins = std::collections::BTreeMap::from([("SPIRA_RUN".to_string(), run.path().display().to_string())]);
    struct Pins(std::collections::BTreeMap<String, String>, std::path::PathBuf);
    impl task_kernel::Settings for Pins {
        fn task_config(&self) -> &std::collections::BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &std::path::Path {
            &self.1
        }
        fn queue_dir(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn repo_map(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn wiki(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }
    let watched = task_kernel::decide::watched::<D, _>(&Pins(pins, run.path().to_path_buf()));
    assert_eq!(
        watched,
        [
            run.path().join("tsd/cert-pass.jsonl"),
            run.path().join("tsd/round-attribution.jsonl")
        ]
    );
}

#[test_id(tnjrsyh)]
#[test]
fn a_wake_asks_the_store_to_publish_through_the_scheduler_and_the_section_is_in_the_store() {
    let store = LcStore::serving("lifecycle-section-it");
    let mut rig = rig(&store);
    assert_eq!(sections(&store), 0, "the served store holds no section before the turn");
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<(&str, Vec<String>)> = rig
        .requested()
        .iter()
        .map(|q| (q.name.as_str(), decider::store_argv(&q.input).unwrap_or_default()))
        .collect();
    assert_eq!(asked, [(STORE_CALL, vec!["publish-section".to_string(), "lifecycle".to_string()])]);
    assert_eq!(sections(&store), 1, "the turn's publish wrote the section");
    let got: serde_json::Value =
        serde_json::from_str(&store.ok(&["section", "get", "Lifecycle/all"])).expect("the section is json");
    assert_eq!(got["section"]["metadata"]["owner"], "spira-lc", "{got}");
}

#[test_id(tkbgebm)]
#[test]
fn a_phase_the_earlier_release_journaled_is_resumed_so_the_first_publish_is_not_recorded_again() {
    let (stream, tick) = boot();
    let fresh = LcStore::serving("lifecycle-section-fresh");
    let mut first = rig(&fresh);
    first.tick(stream, tick.clone()).expect("the tick runs");
    assert_eq!(states(&first), 1, "a first publish records the phase");

    let store = LcStore::serving("lifecycle-section-resumed");
    let mut resumed = rig(&store);
    resumed
        .journal
        .commit(&Turn {
            state: vec![StateRow {
                task: NAME.into(),
                skey: "phase".into(),
                value: "\"published\"".into(),
                at: 0,
            }],
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    resumed.reopen(row()).expect("the runtime restarts");
    resumed.tick(stream, tick).expect("the tick runs");
    assert_eq!(sections(&store), 1);
    assert_eq!(states(&resumed), 0, "the phase was already published, so the turn changes nothing to carry");
}
