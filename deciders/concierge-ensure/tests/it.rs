//! `concierge.ensure` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, asking `worker-surfaces` for the
//! observation and the alert, and resuming the state the earlier release journaled.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use deciders::concierge_ensure::{
    Decide, Holder, Look, Observation, Reading, ReadingState, Snapshot, ALERT, FIRST_LOOK_MS, OBSERVE,
    SCOPE, SERVICE, START,
};
use std::sync::{Arc, Mutex};

use runtime::event::{EffectSpec, Plane, Registration, HALT_STREAM, SCHEDULER_HALTED};
use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::ports::VirtualClock;
use runtime::taskrig::TaskRig;
use runtime::{Engine, EventKind, MemJournal};

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const JOURNALED_STATE: &str = "concierge.ensure.state";
/// What the earlier release wrote after a start that went red, was mailed, and left the session
/// unconfirmed; the session had acked, which the row records as zero.
const JOURNALED_CARRY: &str = r#"{"held":{"record":null,"holder":{"invocation":"a"},"settings_mtime_ms":null,"release_target":null},"started":{"obs":{"record":null,"holder":{"invocation":"a"},"settings_mtime_ms":null,"release_target":null},"start_failed":true,"alerted":true},"reading_alerted":["unconfirmed"],"reading_acked_ms":0}"#;

fn config() -> Vec<(&'static str, &'static str)> {
    vec![
        ("SPIRA_RUN", "run"),
        ("SPIRA_CLIENT_SETTINGS", "settings"),
        ("SPIRA_RELEASES", "rel"),
        ("SPIRA_SUB_CONTROL_DIR", "sub"),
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

fn holder() -> Option<Holder> {
    Some(Holder { invocation: "a".into() })
}

fn snapshot() -> String {
    serde_json::to_string(&Snapshot {
        obs: Observation { holder: holder(), ..Observation::default() },
        reading: Some(Reading { state: ReadingState::Unconfirmed, since_ms: 0, last_ack_ms: Some(1), unacked: 1 }),
        ..Snapshot::default()
    })
    .unwrap()
}

fn rig() -> TaskRig {
    TaskRig::new(1, row())
        .expect("the row boots")
        .double(OBSERVE, |_| Ok(snapshot()))
        .double(START, |_| Ok(String::new()))
        .double(ALERT, |_| Ok(String::new()))
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

#[test_id(t4k3lw9)]
#[test]
fn the_directory_alone_declares_the_stream_the_requests_and_that_only_the_alert_runs_through_a_halt() {
    let (declared, reg) = registration_with_row::<Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, "concierge.ensure");
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.effects, [OBSERVE, START, ALERT]);
    assert_eq!(declared.signal, [ALERT]);
    assert!(declared.pools.is_empty(), "the requests run in the host pool, the default");
    assert_eq!((reg.plane_of(ALERT), reg.plane_of(OBSERVE)), (Plane::Signal, Plane::Work));
    assert_eq!(boot(), ("concierge.ensure", EventKind::new("concierge.ensure.tick", "")));
}

struct Pins(BTreeMap<String, String>);

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.0
    }
    fn run_dir(&self) -> &Path {
        Path::new("run")
    }
    fn queue_dir(&self) -> &Path {
        Path::new("")
    }
    fn repo_map(&self) -> &Path {
        Path::new("")
    }
    fn wiki(&self) -> &Path {
        Path::new("")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

#[test_id(tceco94)]
#[test]
fn the_row_wakes_on_the_session_record_the_exit_marker_the_settings_the_release_directory_and_both_units() {
    let pins = Pins(config().iter().map(|(k, v)| (k.to_string(), v.to_string())).collect());
    let mut watched = task_kernel::decide::watched::<Decide, _>(&pins);
    watched.sort();
    let mut expected: Vec<PathBuf> =
        ["run/concierge-session", "run/concierge-claude-exited", "settings", "rel"].map(PathBuf::from).into();
    expected.sort();
    assert_eq!(watched, expected);
    assert_eq!(task_kernel::decide::units::<Decide, _>(&pins), [SERVICE, SCOPE]);
}

#[test_id(ttiz2at)]
#[test]
fn the_first_look_names_the_configured_paths_and_the_control_socket_and_starts_the_service() {
    let mut rig = TaskRig::new(1, row())
        .unwrap()
        .double(OBSERVE, |_| Ok(serde_json::to_string(&Snapshot::default()).unwrap()))
        .double(START, |_| Ok(String::new()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    rig.advance(FIRST_LOOK_MS - 1).unwrap();
    assert!(rig.requested().is_empty());
    rig.advance(1).unwrap();
    let look: Look = serde_json::from_str(&rig.requested().iter().find(|q| q.name == OBSERVE).unwrap().input).unwrap();
    assert_eq!(
        look,
        Look {
            run: "run".into(),
            settings: "settings".into(),
            releases: "rel".into(),
            sub_socket: "run/sub/concierge.sock".into(),
        }
    );
    assert_eq!(asked(&rig, START), 1);
}

#[test_id(tkhnkd9)]
#[test]
fn a_control_directory_that_is_empty_refuses_the_row_by_name_and_it_asks_nothing() {
    let empty: Vec<(&str, &str)> = config().into_iter().map(|(k, v)| (k, if k == "SPIRA_SUB_CONTROL_DIR" { "" } else { v })).collect();
    let (_, reg) = registration_with_row::<Decide>(DECLARATION, ROW, &empty);
    assert!(reg.refused.as_deref().is_some_and(|why| why.contains("SPIRA_SUB_CONTROL_DIR")), "{:?}", reg.refused);
    let mut rig = TaskRig::new(1, reg).unwrap();
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    rig.advance(FIRST_LOOK_MS).unwrap();
    assert!(rig.requested().is_empty());
}

#[test_id(tbpw5j4)]
#[test]
fn a_start_alert_and_reading_mail_the_earlier_release_journaled_are_not_sent_again() {
    let (stream, tick) = boot();
    let mut resumed = rig();
    resumed.deliver(stream, EventKind::new(JOURNALED_STATE, JOURNALED_CARRY)).unwrap();
    resumed.tick(stream, tick.clone()).unwrap();
    assert_eq!(asked(&resumed, OBSERVE), 1, "no first-look delay for a task that has looked");
    assert_eq!(
        (asked(&resumed, START), asked(&resumed, ALERT)),
        (0, 0),
        "nothing is started or mailed twice: {:?}",
        resumed.requested()
    );

    let unsent = JOURNALED_CARRY.replace(r#""alerted":true"#, r#""alerted":false"#).replace(r#""reading_alerted":["unconfirmed"]"#, r#""reading_alerted":[]"#);
    let mut control = rig();
    control.deliver(stream, EventKind::new(JOURNALED_STATE, &unsent)).unwrap();
    control.tick(stream, tick).unwrap();
    assert_eq!(asked(&control, ALERT), 2, "what the journal had not yet mailed is mailed: {:?}", control.requested());
}

#[derive(Default)]
struct Ran(Mutex<Vec<String>>);

impl EffectRunner for Ran {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        self.0.lock().unwrap().push(spec.name.clone());
        if spec.name == OBSERVE {
            Ok(snapshot())
        } else {
            Ok(String::new())
        }
    }
}

/// The requests that run once the scheduler is halted, after a first look that was asked and not
/// yet answered when the halt came.
fn ran_after_a_halt(declaration: &str) -> Vec<String> {
    let (_, reg) = registration_with_row::<Decide>(declaration, ROW, &config());
    let clock = VirtualClock::new(0);
    let engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), vec![reg], 1).unwrap();
    let (stream, tick) = boot();
    let mut before = VirtualDriver::new(engine, clock.clone(), Arc::new(Ran::default()))
        .with_held([OBSERVE.to_string()]);
    before.engine_mut().start(stream, tick);
    before.run_until(FIRST_LOOK_MS + 1).unwrap();
    let ran = Arc::new(Ran::default());
    let mut halted = VirtualDriver::new(before.into_engine(), clock, ran.clone());
    halted
        .submit(Submit::new("halt", HALT_STREAM, EventKind::new(SCHEDULER_HALTED, "test")))
        .unwrap();
    halted.run_until(FIRST_LOOK_MS + 60_000).unwrap();
    assert!(halted.engine().is_halted());
    let ran = ran.0.lock().unwrap().clone();
    ran
}

#[test_id(tx24mll)]
#[test]
fn an_alert_decided_during_a_halt_is_still_sent_and_without_the_declaration_it_is_held() {
    assert_eq!(ran_after_a_halt(DECLARATION), [OBSERVE, ALERT]);
    let held = DECLARATION.lines().filter(|l| !l.starts_with("signal")).collect::<Vec<_>>().join("\n");
    assert_ne!(held, DECLARATION.trim_end(), "the shipped declaration names the alert as signal");
    assert_eq!(ran_after_a_halt(&held), [OBSERVE]);
}
