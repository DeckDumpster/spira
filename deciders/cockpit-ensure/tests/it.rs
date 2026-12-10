//! `cockpit.ensure` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, asking `worker-surfaces` for the
//! observation and the unit manager for the start, and resuming the state the earlier release
//! journaled.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use deciders::cockpit_ensure::{Conf, Decide, Observation, BOOT_DELAY_MS, OBSERVE, UNIT, UNIT_START_INSTALLED};
use runtime::event::Registration;
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const JOURNALED_STATE: &str = "cockpit.ensure.state";
/// What the earlier release wrote as this task's carry after a start against socket `s1`.
const JOURNALED_CARRY: &str = r#"{"held":{"socket":"s1","moved_ns":null,"down":false,"health_mtime_ns":null,"layout_mtime_ns":null,"conf":{"right_pct":33,"mouse":true,"clipboard":true,"idle_secs":21600}},"started_ms":7}"#;

fn config() -> Vec<(&'static str, &'static str)> {
    vec![("SPIRA_RELEASE", "rel")]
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

fn seen(socket: &str) -> String {
    serde_json::to_string(&Observation {
        socket: Some(socket.into()),
        conf: Conf { right_pct: 33, mouse: true, clipboard: true, idle_secs: 21_600 },
        ..Observation::default()
    })
    .unwrap()
}

fn rig(socket: &'static str) -> TaskRig {
    TaskRig::new(1, row())
        .expect("the row boots")
        .double(OBSERVE, move |_| Ok(seen(socket)))
        .double(UNIT_START_INSTALLED, |_| Ok(String::new()))
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

#[test_id(tdfo326)]
#[test]
fn the_directory_alone_declares_the_stream_the_two_requests_and_that_nothing_runs_through_a_halt() {
    let (declared, _) = registration_with_row::<Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, "cockpit.ensure");
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.effects, [OBSERVE, UNIT_START_INSTALLED]);
    assert!(declared.signal.is_empty() && declared.pools.is_empty());
    assert_eq!(boot(), ("cockpit.ensure", EventKind::new("cockpit.ensure.tick", "")));
}

struct Pins(BTreeMap<String, String>, PathBuf);

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.0
    }
    fn run_dir(&self) -> &Path {
        &self.1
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

#[test_id(t4li286)]
#[test]
fn the_row_wakes_on_the_down_marker_the_change_stamp_the_release_binaries_and_the_end_of_its_unit() {
    let pins = Pins(config().iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), "run".into());
    let watched = task_kernel::decide::watched::<Decide, _>(&pins);
    for expected in ["run/cockpit.down", "run/cockpit.moved", "rel/bin"] {
        assert!(watched.contains(&PathBuf::from(expected)), "{expected} in {watched:?}");
    }
    assert_eq!(task_kernel::decide::units::<Decide, _>(&pins), [UNIT]);
    let unset = Pins([("SPIRA_RELEASE".to_string(), String::new())].into(), "run".into());
    assert!(!task_kernel::decide::watched::<Decide, _>(&unset).contains(&PathBuf::from("bin")));
}

#[test_id(t75dxgm)]
#[test]
fn the_first_look_waits_out_the_boot_delay_and_starts_the_unit_once_for_an_unchanged_cockpit() {
    let mut rig = rig("s1");
    let (stream, tick) = boot();
    rig.tick(stream, tick.clone()).unwrap();
    rig.advance(BOOT_DELAY_MS - 1).unwrap();
    assert!(rig.requested().is_empty());
    rig.advance(1).unwrap();
    assert_eq!((asked(&rig, OBSERVE), asked(&rig, UNIT_START_INSTALLED)), (1, 1));
    let start = rig.requested().iter().find(|q| q.name == UNIT_START_INSTALLED).unwrap();
    assert_eq!(start.key, format!("cockpit.ensure:{BOOT_DELAY_MS}"));
    assert!(start.input.contains(UNIT), "{}", start.input);
    rig.deliver(stream, tick).unwrap();
    assert_eq!(asked(&rig, UNIT_START_INSTALLED), 1, "an unchanged cockpit is left alone");
}

#[test_id(tvfrram)]
#[test]
fn an_observation_that_failed_starts_nothing() {
    let mut rig = TaskRig::new(1, row()).unwrap().double(OBSERVE, |_| Err("no layout conf".into()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    rig.advance(BOOT_DELAY_MS).unwrap();
    assert_eq!((asked(&rig, OBSERVE), asked(&rig, UNIT_START_INSTALLED)), (1, 0));
}

#[test_id(t3ilr9s)]
#[test]
fn the_start_the_earlier_release_journaled_is_not_asked_again_for_the_same_cockpit_and_is_for_a_moved_one() {
    let (stream, tick) = boot();
    let mut same = rig("s1");
    same.deliver(stream, EventKind::new(JOURNALED_STATE, JOURNALED_CARRY)).unwrap();
    same.tick(stream, tick.clone()).unwrap();
    assert_eq!(asked(&same, OBSERVE), 1, "no boot delay for a task that has looked");
    assert_eq!(asked(&same, UNIT_START_INSTALLED), 0);

    let mut moved = rig("s2");
    moved.deliver(stream, EventKind::new(JOURNALED_STATE, JOURNALED_CARRY)).unwrap();
    moved.tick(stream, tick.clone()).unwrap();
    assert_eq!(asked(&moved, UNIT_START_INSTALLED), 1);

    let mut fresh = rig("s1");
    fresh.tick(stream, tick).unwrap();
    assert_eq!(asked(&fresh, OBSERVE), 0, "with nothing journaled the first look waits");
}
