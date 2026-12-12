//! `asks.verify` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, reading the ask-labelled beads as a declared fact, asking a program for each
//! check, close and withdraw and the store for the work beads' states; and resuming the asks the
//! earlier release journaled.

use std::sync::{Arc, Mutex};

use decider::{Ask, Decider, Facts};
use deciders::asks_verify::{
    CheckOutcome, Decide, Job, ASKS, CADENCE_KEY, CHECK, CLOSE, LABEL_KEY, NAME, TIMEOUT_KEY, WITHDRAW,
};
use runtime::event::{EventKind, Registration};
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const LABEL: &str = "ask-pin";

fn config() -> Vec<(&'static str, &'static str)> {
    vec![(CADENCE_KEY, "45"), (LABEL_KEY, LABEL), (TIMEOUT_KEY, "30")]
}

fn row() -> Registration {
    registration_with_row::<Decide>(DECLARATION, ROW, &config()).1
}

fn boot() -> (&'static str, EventKind) {
    let declared = registration_with_row::<Decide>(DECLARATION, ROW, &config()).0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

/// The store's one open ask, which carries a check and names one work bead.
struct Listed(Arc<Mutex<Vec<Ask>>>);

impl runtime::facts::FactSource for Listed {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        assert_eq!(task, NAME);
        *self.0.lock().unwrap() = asks.to_vec();
        Ok(Facts {
            reads: [(
                ASKS.to_string(),
                serde_json::json!([{
                    "id": "sp-ask",
                    "issue_type": "task",
                    "labels": [LABEL, "work-bead:sp-w"],
                    "description": "VERIFY: test -f done",
                }])
                .to_string(),
            )]
            .into(),
            ..Facts::default()
        })
    }
}

type Asked = Arc<Mutex<Vec<(String, String)>>>;

fn rig_over(
    store: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
) -> (TaskRig, Asked, Arc<Mutex<Vec<Ask>>>) {
    let asked: Asked = Arc::default();
    let facts = Arc::new(Mutex::new(vec![]));
    let log = |name: &'static str, asked: &Asked| {
        let asked = asked.clone();
        move |input: &str| {
            asked.lock().unwrap().push((name.to_string(), input.to_string()));
            let job: Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
            Ok(job.id)
        }
    };
    let checked = asked.clone();
    let rig = TaskRig::new(1, row())
        .expect("the row boots")
        .with_facts(Arc::new(Listed(facts.clone())))
        .double(CHECK, move |input| {
            checked.lock().unwrap().push((CHECK.to_string(), input.to_string()));
            let job: Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
            serde_json::to_string(&CheckOutcome { id: job.id, rc: 0, output: "ok".into() })
                .map_err(|e| e.to_string())
        })
        .double(CLOSE, log(CLOSE, &asked))
        .double(WITHDRAW, log(WITHDRAW, &asked))
        .double(STORE_CALL, store);
    (rig, asked, facts)
}

fn names(asked: &Asked) -> Vec<String> {
    asked.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
}

#[test_id(t4kd7zw)]
#[test]
fn the_directory_alone_declares_what_wakes_the_row_its_pools_and_the_requests_it_asks() {
    let (declared, _) = registration_with_row::<Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.asks.verify"));
    assert_eq!(declared.wakes, ["planning/", "lifecycle/"]);
    assert_eq!(declared.effects, [CHECK, CLOSE, WITHDRAW, STORE_CALL, "watch.publish"]);
    assert_eq!(declared.period.map(|p| p.duty), Some(task_declaration::Duty::Poll));
    assert_eq!(declared.pools.get(CLOSE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get(WITHDRAW), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get(CHECK), None, "the check runs in the host pool");
}

#[test_id(tn3v8qe)]
#[test]
fn a_passing_check_closes_the_ask_and_withdraws_it_from_the_work_beads_the_store_says_are_live() {
    let (mut rig, asked, facts) = rig_over(|_| Ok(r#"[{"bead_id":"sp-w","state":"WORKING"}]"#.into()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(
        *facts.lock().unwrap(),
        Decide::labelled(LABEL).declares(),
        "the ask read is the declared one, over the configured label"
    );
    assert_eq!(names(&asked), [CHECK, CLOSE, WITHDRAW]);
    let check: Job = serde_json::from_str(&asked.lock().unwrap()[0].1).unwrap();
    assert_eq!((check.id.as_str(), check.cmd.as_str(), check.timeout_secs), ("sp-ask", "test -f done", 30));
    let withdraw: Job = serde_json::from_str(&asked.lock().unwrap()[2].1).unwrap();
    assert_eq!((withdraw.id.as_str(), withdraw.work.as_str()), ("sp-ask", "sp-w"));
}

#[test_id(tr1g5mh)]
#[test]
fn a_work_bead_the_store_says_is_landed_is_not_withdrawn_from() {
    let (mut rig, asked, _) = rig_over(|_| Ok(r#"[{"bead_id":"sp-w","state":"LANDED"}]"#.into()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(names(&asked), [CHECK, CLOSE]);
}

#[test_id(tw9c2ya)]
#[test]
fn the_work_beads_states_are_read_from_a_served_store_as_the_scheduler_runs_the_call() {
    let store = LcStore::serving("asks-verify-it");
    store.ok(&["create-bead", "sp-w", "--repo", "spira", "--ready"]);
    let socket = store.socket().to_path_buf();
    let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let kept = calls.clone();
    let (mut rig, asked, _) = rig_over(move |input| {
        kept.lock().unwrap().push(decider::store_argv(input).ok_or("no argv")?);
        runtime::ports::task_scope::as_task(NAME, || store_call(&socket, FETCH_BOUND, input))
    });
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(*calls.lock().unwrap(), [["list", "--ids", "sp-w"].map(String::from).to_vec()]);
    assert_eq!(names(&asked), [CHECK, CLOSE, WITHDRAW], "a ready bead is still the builder's");
}

#[test_id(tz6p0ub)]
#[test]
fn an_ask_the_earlier_release_journaled_as_satisfied_is_not_checked_again() {
    let (stream, tick) = boot();
    let (mut fresh, asked, _) = rig_over(|_| Ok("[]".into()));
    fresh.tick(stream, tick.clone()).expect("the tick runs");
    assert_eq!(names(&asked)[0], CHECK);

    let (mut resumed, asked, _) = rig_over(|_| Ok("[]".into()));
    resumed
        .journal
        .commit(&Turn {
            state: vec![StateRow {
                task: NAME.into(),
                skey: "asks/sp-ask".into(),
                value: r#"{"key":"sp-ask","value":"satisfied"}"#.into(),
                at: 0,
            }],
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    resumed.reopen(row()).expect("the runtime restarts");
    resumed.tick(stream, tick).expect("the tick runs");
    assert!(names(&asked).is_empty(), "{:?}", asked.lock().unwrap());
}
