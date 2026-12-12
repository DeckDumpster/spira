//! `overrides` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, asking the host program for a pass on a wake, holding a failed pass as a
//! condition until one succeeds, and resuming the state the earlier release journaled.

use deciders::overrides as ov;
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const CONFIG: &[(&str, &str)] = &[(ov::INTERVAL_KEY, "61"), (ov::DIR_KEY, "overrides")];
const GAP_MS: u64 = 61_000;

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration::<ov::Decide>(DECLARATION, CONFIG)
}

fn booted(apply: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static) -> TaskRig {
    let (declared, reg) = registered();
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .double(ov::APPLY, apply)
        .double(ov::PUBLISH, |_| Ok(String::new()));
    rig.tick(stream, tick).expect("the boot tick");
    rig
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

fn published(rig: &TaskRig) -> Vec<serde_json::Value> {
    rig.requested()
        .iter()
        .filter(|q| q.name == ov::PUBLISH)
        .map(|q| serde_json::from_str(&q.input).expect("a publish is json"))
        .collect()
}

#[test_id(t00oxuk)]
#[test]
fn the_directory_alone_declares_the_pass_the_publish_and_the_two_keys_and_no_period() {
    let (declared, _) = registered();
    assert_eq!(declared.name, ov::NAME);
    assert_eq!(declared.effects, [ov::APPLY, ov::PUBLISH]);
    assert_eq!(declared.keys, [ov::INTERVAL_KEY, ov::DIR_KEY]);
    assert_eq!(declared.stream_name(), "watch.overrides");
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert!(declared.pools.is_empty(), "the pass runs in the host pool, the default");
}

#[test_id(tk3frsn)]
#[test]
fn a_boot_probes_one_pass_and_no_timer_brings_the_next() {
    let mut rig = booted(|_| Ok(String::new()));
    assert_eq!(asked(&rig, ov::APPLY), 1);
    assert!(!rig.requested()[0].journaled, "an idle wake writes no store row");
    rig.advance(GAP_MS).unwrap();
    assert_eq!(asked(&rig, ov::APPLY), 1, "no timer probes again");
    assert!(published(&rig).is_empty());
}

#[test_id(t7qkzgt)]
#[test]
fn a_failed_pass_is_held_naming_why_and_the_next_pass_that_succeeds_clears_it() {
    let n = std::sync::atomic::AtomicUsize::new(0);
    let mut rig = booted(move |_| match n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
        0 => Err("override x dirty".into()),
        _ => Ok(String::new()),
    });
    let held = published(&rig);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].to_string().contains("apply pass failed: override x dirty"));
    rig.advance(GAP_MS).unwrap();
    let (_, stream, tick) = task_kernel::decide::boot(&registered().0.name);
    rig.tick(stream, tick).unwrap();
    let after = published(&rig);
    let cleared = after.last().unwrap();
    assert!(cleared["set"].as_object().unwrap().is_empty(), "{after:?}");
    assert_eq!(cleared["clear"].as_array().unwrap().len(), 1);
}

#[test_id(taj3bfc)]
#[test]
fn a_pass_that_timed_out_is_held_as_timed_out() {
    let (declared, reg) = registered();
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .timing_out()
        .double(ov::PUBLISH, |_| Ok(String::new()));
    rig.tick(stream, tick).unwrap();
    assert!(published(&rig)[0].to_string().contains("timed out"));
}

#[test_id(t3e0zot)]
#[test]
fn the_state_the_earlier_release_journaled_is_resumed_so_a_held_failure_is_said_again_and_cleared() {
    let (declared, reg) = registered();
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .double(ov::APPLY, |_| Ok(String::new()))
        .double(ov::PUBLISH, |_| Ok(String::new()));
    let line = "overrides: apply pass failed: gone";
    let journaled = serde_json::json!({
        "watch": {
            "held": [{"id": "failed/x", "subject": "all", "line": line}],
            "published": {"all": {"level": "overrides:", "text": line, "since": 5, "at": 6}}
        }
    });
    rig.deliver(
        declared.stream_name().as_str(),
        EventKind::new("overrides.state", &journaled.to_string()),
    )
    .unwrap();
    rig.tick(stream, tick).unwrap();
    let said = published(&rig);
    assert!(
        said.iter().any(|p| p["published"]["all"]["text"] == line),
        "the held line is said again: {said:?}"
    );
    let cleared = said.last().unwrap();
    assert_eq!(cleared["clear"].as_array().map(Vec::len), Some(1), "{said:?}");
}

#[test_id(t7veld1)]
#[test]
fn a_pass_still_inside_its_deadline_is_not_asked_for_again_by_the_next_wake() {
    let (declared, reg) = registered();
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .hanging(ov::APPLY)
        .double(ov::PUBLISH, |_| Ok(String::new()));
    rig.tick(stream, tick).unwrap();
    assert_eq!(asked(&rig, ov::APPLY), 1);
    rig.advance(GAP_MS).unwrap();
    assert_eq!(asked(&rig, ov::APPLY), 1, "{:?}", rig.requested());
}
