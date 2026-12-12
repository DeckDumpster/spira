//! `incident.settle` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, deciding from the incident and fix rows the store hands over as facts,
//! asking a program for the landings and the detector and the store for the writes, and resuming
//! the state the earlier release journaled.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use decider::{Ask, Decider, Facts};
use deciders::incident_settle::{
    Decide, Detector, Landing, Look, Reading, Readings, CADENCE_KEY, FIXES, FIX_CONTENT, HOPS, INCIDENTS, LOG,
    NAME, OBSERVE, RELEASES_KEY,
};
use runtime::event::{EventKind, Registration, TopicChanged, TOPIC_STREAM};
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

use super::{declared_wake, registration_with_row, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const LABEL: &str = "incident-pin";

fn config() -> Vec<(&'static str, &'static str)> {
    vec![
        (CADENCE_KEY, "45"),
        ("SPIRA_DB", "db-pin"),
        ("SPIRA_INCIDENT_LABEL", LABEL),
        ("SPIRA_INCIDENT_LOG", "log-pin"),
        (RELEASES_KEY, "pinned/releases"),
        ("SPIRA_HOME_REPO", "repo-pin"),
        ("SPIRA_RELEASE", "release-pin"),
    ]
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

/// The store's rows: one open incident waiting on `sp-fix`, whose lifecycle row reads LANDED.
struct Rows {
    asked: Arc<Mutex<Vec<Ask>>>,
}

impl runtime::facts::FactSource for Rows {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        assert_eq!(task, NAME);
        *self.asked.lock().unwrap() = asks.to_vec();
        let mut f = Facts::default();
        f.reads.insert(
            INCIDENTS.into(),
            r#"[{"id":"sp-inc","status":"open","labels":["incident-pin"],
                "external_ref":"incident:u.service","created_at":"2027-01-15T07:00:00Z",
                "dependencies":[{"issue_id":"sp-inc","depends_on_id":"sp-fix","dep_type":"blocks"}]}]"#
                .into(),
        );
        f.reads.insert(
            FIXES.into(),
            r#"[{"bead_id":"sp-fix","state":"LANDED","reason":""}]"#.into(),
        );
        for hop in HOPS {
            f.reads.insert(hop.into(), "[]".into());
        }
        f.reads.insert(
            FIX_CONTENT.into(),
            r#"[{"id":"sp-fix","labels":["repo:repo-pin"]}]"#.into(),
        );
        Ok(f)
    }
}

/// The program's reading of the one incident: its fix in force at `abc123`, its detector quiet.
fn landed_quiet(input: &str) -> Result<String, String> {
    let look: Look = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let incidents = look
        .incidents
        .iter()
        .map(|i| Reading {
            id: i.id.clone(),
            landings: i.fixes.iter().map(|_| Landing::InForce("abc123".into())).collect(),
            detector: Detector::Quiet,
            fired: "settle-fired:pin".into(),
            ..Reading::default()
        })
        .collect();
    serde_json::to_string(&Readings { incidents }).map_err(|e| e.to_string())
}

type Writes = Arc<Mutex<Vec<Vec<String>>>>;

/// A store call's argv and what the store answered.
type Called = (Vec<String>, Result<String, String>);

/// The row over those rows, the program answering the observe and the log, and each store call
/// answered by `store`.
fn rig_with(store: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static) -> (TaskRig, Writes, Arc<Mutex<Vec<Ask>>>) {
    let asked = Arc::new(Mutex::new(vec![]));
    let writes: Writes = Arc::default();
    let kept = writes.clone();
    let rig = TaskRig::new(1, row())
        .expect("the row boots")
        .with_facts(Arc::new(Rows { asked: asked.clone() }))
        .double(OBSERVE, landed_quiet)
        .double(LOG, |_| Ok("logged".into()))
        .double(STORE_CALL, move |input| {
            kept.lock().unwrap().push(decider::store_argv(input).ok_or("no argv")?);
            store(input)
        });
    (rig, writes, asked)
}

fn rig() -> (TaskRig, Writes, Arc<Mutex<Vec<Ask>>>) {
    rig_with(|_| Ok(String::new()))
}

fn requested(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|r| r.name == name).count()
}

#[test_id(tsmv3nk)]
#[test]
fn the_directory_alone_declares_what_wakes_the_row_what_it_reads_the_pools_and_the_requests() {
    let (declared, _) = registration_with_row::<Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.incident.settle"));
    assert_eq!(
        declared.wakes,
        ["lifecycle/", "planning/", "incidents/", "readiness/", "deliveries/"]
    );
    assert_eq!(declared.reads, ["locks/lifecycle/"]);
    assert_eq!(declared.effects, [OBSERVE, LOG, STORE_CALL]);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.pools.get(OBSERVE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get(LOG), Some(&task_declaration::Pool::Host));
    assert_eq!(declared.pools.get(STORE_CALL), None, "the store call is the scheduler's own");
}

#[test_id(tqx8d1h)]
#[test]
fn the_row_wakes_on_the_release_directory_the_key_names() {
    struct Pins(BTreeMap<String, String>);
    impl task_kernel::Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &std::path::Path {
            std::path::Path::new("")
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
    let pins = Pins(BTreeMap::from([(RELEASES_KEY.to_string(), "pinned/releases".to_string())]));
    assert_eq!(
        task_kernel::decide::watched::<Decide, _>(&pins),
        [std::path::PathBuf::from("pinned/releases")]
    );
}

#[test_id(t0hw6ru)]
#[test]
fn a_wake_decides_from_the_incident_and_fix_rows_it_is_handed_and_asks_the_store_to_close() {
    let (mut rig, writes, asked) = rig();
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(
        *asked.lock().unwrap(),
        Decide::labelled(LABEL).declares(),
        "the facts asked are the declared ones, over the configured label"
    );
    let observe = rig.requested().iter().find(|r| r.name == OBSERVE).expect("the program is asked");
    let look: Look = serde_json::from_str(&observe.input).unwrap();
    assert_eq!(
        (
            look.incidents[0].id.as_str(),
            look.incidents[0].fixes[0].target.as_str(),
            look.incidents[0].fixes[0].state.as_str(),
            look.incidents[0].fixes[0].repo.as_deref(),
        ),
        ("sp-inc", "sp-fix", "LANDED", Some("repo-pin")),
        "the rows the scheduler read are what the program is handed"
    );
    assert_eq!(
        *writes.lock().unwrap(),
        [["close", "sp-inc", "--reason-file", "-", "--actor", "incident"].map(String::from)]
    );
    assert_eq!(requested(&rig, LOG), 1, "the close is logged once it is answered");
}

#[test_id(tvu7c2e)]
#[test]
fn a_close_the_store_refuses_reopens_the_incident_and_the_next_wake_asks_it_again() {
    let (mut rig, writes, _) = rig_with(|_| Err("store: refused".into()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(requested(&rig, LOG), 0, "a refused close logs nothing");
    rig.advance(46_000).expect("the gap passes");
    assert_eq!(writes.lock().unwrap().len(), 1, "no timer closes again");
    rig.tick(stream, boot().1).expect("the next wake");
    assert_eq!(writes.lock().unwrap().len(), 2, "the second wake closes again");
}

#[test_id(tpb5k9a)]
#[test]
fn an_incident_the_earlier_release_journaled_as_closing_is_not_closed_a_second_time() {
    let (stream, tick) = boot();
    let (mut fresh, fresh_writes, _) = rig();
    fresh.tick(stream, tick.clone()).expect("the tick runs");
    assert_eq!(fresh_writes.lock().unwrap().len(), 1);

    let (mut resumed, writes, _) = rig();
    resumed
        .journal
        .commit(&Turn {
            state: vec![StateRow {
                task: NAME.into(),
                skey: "incidents/sp-inc".into(),
                value: r#"{"key":"sp-inc","value":"closing"}"#.into(),
                at: 0,
            }],
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    resumed.reopen(row()).expect("the runtime restarts");
    resumed.tick(stream, tick).expect("the tick runs");
    assert!(writes.lock().unwrap().is_empty(), "the close in flight is not asked again");
}

#[test_id(tyd0n4j)]
#[test]
fn the_close_reaches_a_served_store_as_the_scheduler_runs_it_and_a_refusal_reopens_the_incident() {
    let store = LcStore::serving("incident-settle-it");
    let socket = store.socket().to_path_buf();
    let answers: Arc<Mutex<Vec<Result<String, String>>>> = Arc::default();
    let kept = answers.clone();
    let (mut rig, writes, _) = rig_with(move |input| {
        let answer = runtime::ports::task_scope::as_task(NAME, || {
            store_call(&socket, FETCH_BOUND, input)
        });
        kept.lock().unwrap().push(answer.clone());
        answer
    });
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(writes.lock().unwrap().len(), 1);
    let answers = answers.lock().unwrap();
    let refusal = answers[0].clone().expect_err("the served store has no such incident to close");
    assert!(refusal.contains("sp-inc"), "the store names the bead it refused: {refusal}");
    assert_eq!(requested(&rig, LOG), 0, "a refused close logs nothing");
}

/// A reading whose detector still fires after the fix landed: the persisting alarm's note and label.
fn firing(input: &str) -> Result<String, String> {
    let look: Look = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let incidents = look
        .incidents
        .iter()
        .map(|i| Reading {
            id: i.id.clone(),
            landings: i.fixes.iter().map(|_| Landing::InForce("abc123".into())).collect(),
            detector: Detector::Firing("u.service is failed".into()),
            fired: "settle-fired:pin".into(),
            ..Reading::default()
        })
        .collect();
    serde_json::to_string(&Readings { incidents }).map_err(|e| e.to_string())
}

#[test_id(tb9r3xq)]
#[test]
fn a_persisting_alarm_asks_the_served_store_for_a_note_and_a_label_it_has_the_verbs_for() {
    let store = LcStore::serving("incident-settle-note");
    let socket = store.socket().to_path_buf();
    let label_socket = socket.clone();
    let answers: Arc<Mutex<Vec<Called>>> = Arc::default();
    let kept = answers.clone();
    let (rig, _, _) = rig_with(move |input| {
        let answer = runtime::ports::task_scope::as_task(NAME, || store_call(&socket, FETCH_BOUND, input));
        kept.lock().unwrap().push((decider::store_argv(input).ok_or("no argv")?, answer.clone()));
        answer
    });
    let mut rig = rig.double(OBSERVE, firing);
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    let answers = answers.lock().unwrap();
    assert_eq!(answers.len(), 1, "the label waits on a note the store took: {answers:?}");
    let (argv, answer) = &answers[0];
    assert_eq!(argv[..3], ["content", "note", "sp-inc"]);
    let why = answer.clone().expect_err("the served store has no content writer");
    assert!(why.contains("`bd note`"), "the store maps the verb to bd's note: {why}");
    let label = serde_json::json!({"argv": ["content", "label", "add", "sp-inc", "settle-fired:pin"]}).to_string();
    let why = runtime::ports::task_scope::as_task(NAME, || store_call(&label_socket, FETCH_BOUND, &label))
        .expect_err("the served store has no content database");
    assert!(why.contains("no content writer"), "the label verb reaches the content writer: {why}");
}

const ABSENT: u8 = 0;
const ARRIVED: u8 = 1;

/// A rig with the row's declared wake, whose observe reads the fix on the base alone until `state`
/// is `ARRIVED`, and then in force, with a detector quiet (or, in `firing`, still firing
/// until then).
fn woken_rig(state: &Arc<AtomicU8>, firing_until_arrived: bool) -> (TaskRig, Writes, Pins) {
    let run = testkit::TempDir::new("incident-settle-wake");
    let pins = Pins::of(&config(), run.path());
    let (declared, reg) = registration_with_row::<Decide>(DECLARATION, ROW, &config());
    let wake = declared_wake::<Decide>(&declared, &pins);
    assert_eq!(wake.units, ["*"]);
    let seen = state.clone();
    let writes: Writes = Arc::default();
    let kept = writes.clone();
    let rig = TaskRig::new(1, reg.with_wake(wake))
        .expect("the row boots")
        .with_sweep()
        .with_facts(Arc::new(Rows { asked: Arc::default() }))
        .double(OBSERVE, move |input| {
            let look: Look = serde_json::from_str(input).map_err(|e| e.to_string())?;
            let here = seen.load(Ordering::SeqCst) == ARRIVED;
            let incidents = look
                .incidents
                .iter()
                .map(|i| Reading {
                    id: i.id.clone(),
                    landings: i
                        .fixes
                        .iter()
                        .map(|_| if here || firing_until_arrived { Landing::InForce("abc123".into()) } else { Landing::OnBase("abc123".into()) })
                        .collect(),
                    detector: if firing_until_arrived && !here {
                        Detector::Firing("u.service is failed".into())
                    } else {
                        Detector::Quiet
                    },
                    fired: "settle-fired:pin".into(),
                    ..Reading::default()
                })
                .collect();
            serde_json::to_string(&Readings { incidents }).map_err(|e| e.to_string())
        })
        .double(LOG, |_| Ok("logged".into()))
        .double(STORE_CALL, move |input| {
            kept.lock().unwrap().push(decider::store_argv(input).ok_or("no argv")?);
            Ok(String::new())
        });
    (rig, writes, pins)
}

#[test_id(tr7k3pe)]
#[test]
fn a_fix_not_yet_in_force_waits_for_the_activation_and_the_changed_releases_directory_closes_the_incident() {
    let state = Arc::new(AtomicU8::new(ABSENT));
    let (mut rig, writes, _) = woken_rig(&state, false);
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(requested(&rig, OBSERVE), 1);
    rig.advance(3_600_000).expect("an idle hour passes");
    assert_eq!(requested(&rig, OBSERVE), 1, "no time re-looks at a fix not in force");
    assert!(writes.lock().unwrap().is_empty());
    state.store(ARRIVED, Ordering::SeqCst);
    rig.deliver_files(&["pinned/releases/current"]).expect("the activation is heard");
    rig.advance(120_000).expect("the gap passes");
    assert_eq!(requested(&rig, OBSERVE), 2);
    assert_eq!(
        *writes.lock().unwrap(),
        [["close", "sp-inc", "--reason-file", "-", "--actor", "incident"].map(String::from)]
    );
}

#[test_id(t2m9xwc)]
#[test]
fn a_firing_detector_waits_for_the_end_of_its_unit_and_the_quiet_reading_after_it_closes_the_incident() {
    let state = Arc::new(AtomicU8::new(ABSENT));
    let (mut rig, writes, _) = woken_rig(&state, true);
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(requested(&rig, OBSERVE), 1);
    let closes = |writes: &Writes| writes.lock().unwrap().iter().filter(|w| w[0] == "close").count();
    rig.advance(3_600_000).expect("an idle hour passes");
    assert_eq!(requested(&rig, OBSERVE), 1, "no time re-looks at a firing detector");
    assert_eq!(closes(&writes), 0);
    state.store(ARRIVED, Ordering::SeqCst);
    let end = TopicChanged { topic: spira_pub::units::topic("u.service"), payload: "ended".into() };
    rig.deliver(TOPIC_STREAM, end.kind()).expect("the end is heard");
    rig.advance(120_000).expect("the gap passes");
    assert_eq!(requested(&rig, OBSERVE), 2);
    assert_eq!(closes(&writes), 1);
}
