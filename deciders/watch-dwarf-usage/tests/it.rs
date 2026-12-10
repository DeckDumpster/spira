//! `watch.dwarf_usage` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the period it declares, asking `worker-host` for a sample and
//! asking again one period after each wake whatever the sample answered.

use runtime::event::Registration;
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const SAMPLE: &str = "watch.dwarf_usage.sample";
const PERIOD_MS: u64 = 90_000;

fn registered() -> (task_declaration::Declaration, Registration) {
    registration_with_row::<deciders::watch_dwarf_usage::Decide>(DECLARATION, ROW, &[("SPIRA_RUNTIME_DWARF_USAGE_SECS", "90"), ("SPIRA_METRICS_ENDPOINT", "")])
}

fn boot() -> (&'static str, EventKind) {
    let declared = registered().0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn samples(rig: &TaskRig) -> usize {
    rig.requested().iter().filter(|q| q.name == SAMPLE).count()
}

#[test_id(t0w5nu7)]
#[test]
fn the_directory_alone_declares_the_stream_and_a_sampler_period_with_its_reason() {
    let (declared, _) = registered();
    assert_eq!(declared.name, "watch.dwarf_usage");
    assert_eq!(declared.stream.as_deref(), Some("watch.dwarf_usage"));
    let period = declared.period.expect("a period");
    assert_eq!(period.duty, task_declaration::Duty::Sampler);
    assert_eq!(period.why, "cgroup counters no event reports");
    assert_eq!(declared.effects, [SAMPLE]);
    assert!(declared.pools.is_empty(), "the sample runs in the host pool, the default");
}

#[test_id(twwprip)]
#[test]
fn a_wake_asks_one_memory_only_sample_and_the_period_asks_again_whatever_it_answered() {
    for answer in [Ok("pushed".to_string()), Err("metrics endpoint is not configured".to_string())] {
        let mut rig = TaskRig::new(1, registered().1).expect("the row boots").double(SAMPLE, move |_| answer.clone());
        let (stream, tick) = boot();
        rig.tick(stream, tick).unwrap();
        assert_eq!(samples(&rig), 1);
        assert!(rig.requested().iter().all(|q| !q.journaled), "a sample journals nothing");
        rig.advance(PERIOD_MS - 1).unwrap();
        assert_eq!(samples(&rig), 1);
        rig.advance(1).unwrap();
        assert_eq!(samples(&rig), 2);
        rig.advance(2 * PERIOD_MS).unwrap();
        assert_eq!(samples(&rig), 4);
    }
}

#[test_id(t8rkal0)]
#[test]
fn a_sample_that_timed_out_or_was_lost_at_a_restart_is_asked_again_a_period_after_the_wake() {
    let (stream, tick) = boot();
    let mut late = TaskRig::new(1, registered().1).unwrap().timing_out();
    late.tick(stream, tick.clone()).unwrap();
    late.advance(PERIOD_MS).unwrap();
    assert_eq!(samples(&late), 2);

    let mut lost = TaskRig::new(1, registered().1).unwrap().hanging(SAMPLE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    lost.advance(PERIOD_MS).unwrap();
    assert!(samples(&lost) >= 2);
}
