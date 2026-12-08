//! Observe mode: a task's writes are recorded as `effect.shadowed` and never run, its probes
//! run, and switching it to `Act` after a restart runs nothing it shadowed.

use std::sync::Arc;

use runtime::conformance::trace;
use runtime::journal::MemJournal;
use runtime::ports::VirtualClock;
use runtime::*;

/// On `start`: one write and one probe. On the probe's answer: a carried-state note.
struct Task;
impl Handler for Task {
    fn interests(&self) -> &[EventKindTag] {
        &["start", EFFECT_SUCCEEDED]
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        if ev.kind.tag == "start" {
            vec![
                Command::Effect(EffectSpec {
                    name: "write".into(),
                    input: ev.kind.body.clone(),
                    deadline_ms: 1000,
                    key: "write".into(),
                }),
                Command::Probe(EffectSpec {
                    name: "read".into(),
                    input: String::new(),
                    deadline_ms: 1000,
                    key: "read".into(),
                }),
            ]
        } else {
            vec![Command::Emit(EventKind::new("observed", &ev.kind.body))]
        }
    }
}

fn regs(mode: Mode) -> Vec<Registration> {
    vec![Registration::new("task", Task).with_mode(mode)]
}

fn count(j: &dyn Journal, tag: &str) -> usize {
    trace(j).iter().filter(|e| e.2 == tag).count()
}

#[test_id(tx3h4dk)]
#[test]
fn act_mode_requests_the_write() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let mut e = Engine::open(j.clone(), Arc::new(clock), regs(Mode::Act), 1).unwrap();
    e.submit("s1", "s", EventKind::new("start", "p")).unwrap();
    e.run_until_idle().unwrap();
    assert_eq!(count(&*j, EFFECT_REQUESTED), 1);
    assert_eq!(count(&*j, EFFECT_SHADOWED), 0);
}

/// On `start`: one memory-only write.
struct QuietTask;
impl Handler for QuietTask {
    fn interests(&self) -> &[EventKindTag] {
        &["start"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![Command::Quiet(EffectSpec {
            name: "touch".into(),
            input: String::new(),
            deadline_ms: 1000,
            key: "touch".into(),
        })]
    }
}

/// The memory-only writes pending after one `start` under `mode`, halted or not, and what was journaled of them.
fn quiet_writes(mode: Mode, halted: bool) -> (usize, usize) {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let mut e = Engine::open(
        j.clone(),
        Arc::new(clock),
        vec![Registration::new("task", QuietTask).with_mode(mode)],
        1,
    )
    .unwrap();
    if halted {
        e.halt_at_boot("a halt").unwrap();
        e.run_until_idle().unwrap();
        assert!(e.is_halted());
    }
    e.submit("s1", "s", EventKind::new("start", "p")).unwrap();
    e.run_until_idle().unwrap();
    use runtime::Executor;
    (
        e.pending_effects().len(),
        count(&*j, EFFECT_REQUESTED) + count(&*j, EFFECT_SHADOWED),
    )
}

#[test_id(tclu1j7)]
#[test]
fn a_quiet_write_runs_in_act_and_is_not_journaled() {
    assert_eq!(quiet_writes(Mode::Act, false), (1, 0));
}

#[test_id(tqvycdi)]
#[test]
fn a_quiet_write_does_not_run_under_observe() {
    assert_eq!(quiet_writes(Mode::Observe, false), (0, 0));
}

#[test_id(tdgo60b)]
#[test]
fn a_quiet_write_does_not_run_while_a_halt_holds_its_plane() {
    assert_eq!(quiet_writes(Mode::Act, true), (0, 0));
}
