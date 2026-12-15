//! `hold-sweep` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, the engine fetching the holds, the asks and each
//! held bead's history and row from a served `spira-lc` store under the task's name, and what lies
//! in files answered by a double of the observe.

use std::sync::Arc;

use decider::Decider;
use deciders::hold_sweep as hs;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

use super::registration_with_row;

/// The served store holds no content store: its `content show` is answered by an item row with no reference.
struct WithoutContent(StoreFacts);

impl runtime::facts::FactSource for WithoutContent {
    fn fetch(&self, task: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        let is_content = |a: &decider::Ask| {
            matches!(a, decider::Ask::Read { argv, .. } if argv.first() == Some(&decider::Arg::text("content")))
        };
        let rest: Vec<decider::Ask> = asks.iter().filter(|a| !is_content(a)).cloned().collect();
        let mut facts = self.0.fetch(task, &rest)?;
        for ask in asks.iter().filter(|a| is_content(a)) {
            if let decider::Ask::Read { fact, .. } = ask {
                facts.reads.insert(fact.clone(), "[{\"id\":\"sp-held\"}]".into());
            }
        }
        Ok(facts)
    }
}

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

const CONFIG: &[(&str, &str)] = &[
    (hs::SHADOW_KEY, ""),
    (hs::CLAIMS_KEY, "2"),
    (hs::WINDOW_KEY, "45"),
    (hs::DEADLINE_KEY, "777"),
    (hs::FALLBACK_KEY, "1"),
    ("SPIRA_RUNES", "runes"),
    ("SPIRA_STRANDED_RUNNER_MIN_AGE", "600"),
    ("SPIRA_LC_PASSWORD_FILE", "lc-password"),
    ("SPIRA_METRICS_ENDPOINT", ""),
    ("SPIRA_MAIL", ""),
    ("SPIRA_QUEUE_DIR", "queue"),
    ("SPIRA_REPO_MAP", "repos"),
    ("SPIRA_RELEASES", "releases"),
    ("SPIRA_MAX_LIVE_DWARVES", "3"),
    ("SPIRA_MAX_DWARVES", "9"),
    ("SPIRA_RECONCILER_GRACE_SECS", "30"),
    ("SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS", "60"),
    ("SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS", "90"),
    ("SPIRA_INSTANCE", "it"),
    ("SPIRA_WARDEN_LABEL", "warden"),
    ("SPIRA_HOME_REPO_SHIPS_RELEASE", "true"),
    ("SPIRA_SCOPE_LABEL", "scope"),
    (hs::HOME_REPO_KEY, "home-repo"),
    (hs::MATCH_DEADLINE_KEY, "3600"),
];

fn argv(input: &str) -> Vec<String> {
    decider::store_argv(input).expect("a store call names its argv")
}

#[test_id(tnm9f6t)]
#[test]
fn a_wait_whose_no_progress_exits_trip_the_breaker_is_held_by_a_store_write_and_the_reads_are_the_tasks(
) {
    let store = LcStore::serving("hold-sweep-it");
    store.ok(&["create-bead", "sp-held", "--repo", "spira", "--ready"]);
    for _ in 0..2 {
        store.ok(&["hold", "sp-held", "wait", "snooze-until:100", "dwarf"]);
        store.ok(&["unhold", "sp-held", "wait", "dwarf"]);
    }
    store.ok(&["hold", "sp-held", "wait", "snooze-until:100", "dwarf"]);
    let (declared, reg) = registration_with_row::<hs::Decide>(DECLARATION, ROW, CONFIG);
    let socket = store.socket().to_path_buf();
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(WithoutContent(StoreFacts {
            lc_socket: socket.clone(),
            bound: FETCH_BOUND,
        })))
        .double(hs::OBSERVE, |_| {
            serde_json::to_string(&hs::Observed::default()).map_err(|e| e.to_string())
        })
        .double(hs::START, |_| Err("no agent is started here".into()))
        .double(hs::MAIL, |_| Ok(String::new()))
        .double(hs::CASE, |_| Ok(String::new()))
        .double(hs::RECORD, |_| Ok(String::new()))
        .double(STORE_CALL, move |input| store_call(&socket, FETCH_BOUND, input));
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    rig.tick(stream, tick).expect("the turn reads the store");
    rig.advance(0).expect("the sweep runs to its end");

    let writes: Vec<Vec<String>> = rig
        .requested()
        .iter()
        .filter(|q| q.name == STORE_CALL)
        .map(|q| argv(&q.input))
        .collect();
    assert_eq!(writes.len(), 1, "{:?}", rig.requested());
    assert_eq!(writes[0][..3], ["hold", "sp-held", "ask"], "{writes:?}");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let under = read["hold-sweep"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under hold-sweep: {read}"));
    for prefix in ["lifecycle/", "readiness/", "planning/", "history/"] {
        assert!(
            under.iter().any(|p| p == prefix),
            "{prefix} is read under the task: {read}"
        );
    }
}

#[test_id(ts4ytz1)]
#[test]
fn the_directory_alone_declares_the_requests_the_causes_and_the_keys_and_no_period() {
    let (declared, _) = registration_with_row::<hs::Decide>(DECLARATION, ROW, CONFIG);
    assert_eq!(declared.name, hs::NAME);
    assert_eq!(declared.stream_name(), hs::STREAM);
    assert_eq!(
        declared.effects,
        [hs::OBSERVE, hs::RECORD, hs::START, hs::CASE, hs::MAIL, decider::STORE_CALL]
    );
    assert_eq!(declared.wakes, ["lifecycle/", "readiness/", "planning/"]);
    assert_eq!(declared.reads, ["locks/lifecycle/", "history/", "deliveries/", "asks/"]);
    for key in [hs::SHADOW_KEY, hs::CLAIMS_KEY, hs::WINDOW_KEY, hs::DEADLINE_KEY, hs::FALLBACK_KEY, "SPIRA_RUNES"] {
        assert!(declared.keys.iter().any(|k| k == key), "{key}");
    }
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert!(declared.pools.is_empty(), "every request runs in the host pool, the default");
}

struct Pins {
    config: std::collections::BTreeMap<String, String>,
    run: std::path::PathBuf,
}

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &std::collections::BTreeMap<String, String> {
        &self.config
    }
    fn run_dir(&self) -> &std::path::Path {
        &self.run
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

#[test_id(t2couae)]
#[test]
fn the_row_wakes_on_the_diagnosis_directory_and_every_spira_branch_of_any_repository() {
    let pins = Pins {
        config: CONFIG.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        run: "run".into(),
    };
    assert_eq!(
        task_kernel::decide::watched::<hs::Decide, _>(&pins),
        [std::path::PathBuf::from("run/hold-diagnosis")]
    );
    assert_eq!(<hs::Decide as Decider>::TOPICS, ["ref/+/refs/heads/spira/#"]);
}

#[test_id(tbdruv1)]
#[test]
fn the_state_the_earlier_release_journaled_is_resumed_and_an_observe_that_failed_is_not_the_end_of_the_sweep() {
    let store = LcStore::serving("hold-sweep-resume");
    let socket = store.socket().to_path_buf();
    let (declared, reg) = registration_with_row::<hs::Decide>(DECLARATION, ROW, CONFIG);
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .with_facts(Arc::new(StoreFacts { lc_socket: socket, bound: FETCH_BOUND }))
        .double(hs::OBSERVE, |_| Err("worker-host exited".into()))
        .double(hs::MAIL, |_| Ok(String::new()))
        .double("watch.publish", |_| Ok(String::new()));
    let journaled = serde_json::to_string(&hs::Carry::default()).unwrap();
    rig.deliver(stream, runtime::EventKind::new(hs::STATE, &journaled)).unwrap();
    rig.tick(stream, tick).unwrap();
    rig.advance(3_600_000).unwrap();
    let asked = |name: &str| rig.requested().iter().filter(|q| q.name == name).count();
    assert!(asked(hs::OBSERVE) >= 1, "{:?}", rig.requested());
    assert_eq!(asked(hs::START) + asked("store.call"), 0, "a failed look files nothing");
}
