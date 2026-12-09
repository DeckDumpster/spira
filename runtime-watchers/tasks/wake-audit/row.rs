use std::marker::PhantomData;

use task_kernel::{Reads, Task};

use crate::*;

use super::*;

pub struct TaskRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host> TaskRow<S, E> {
    pub const TASK: Task<S, E> =         Task {
            name: NAME,
            reads: Reads::Only(&["task-reads/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: WakeAudit::boot,
            cadence_ms: |s| s.sweep_secs() * 1000,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[READS, WATCH_PUBLISH],
            runners: &[(READS, |e, _, s| {
                e.watch_track(&s.input);
                e.task_reads_undeclared()
            })],
            keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]],
            build: |s| {
                WakeAudit {
                    interval_ms: s.sweep_secs() * 1000,
                }
                .registration()
            },
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("wake-audit.reads", Store),
    ]
};
