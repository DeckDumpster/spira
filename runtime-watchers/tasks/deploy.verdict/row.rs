use std::marker::PhantomData;

use task_kernel::{Reads, Task};

use crate::*;

use super::*;

pub struct TaskRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host> TaskRow<S, E> {
    pub const TASK: Task<S, E> =         Task {
            name: NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[OPERATOR_NOTE],
            boot: DeployVerdict::boot,
            cadence_ms: |_| CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[runtime::ForgeKind::Push, runtime::ForgeKind::Check],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                OBSERVE,
                OPERATOR_NOTE,
                WATCH_PUBLISH,
            ],
            runners: &[
                (OBSERVE, |e, _, s| e.pr_snapshot(&s.input)),
                (OPERATOR_NOTE, |e, _, s| {
                    e.operator_note(&s.input)
                }),
            ],
            keys: &[&["SPIRA_PR_DEPLOY_GIVEUP"]],
            build: |s| s.watchers().tasks.deploy_verdict.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("deploy.verdict.observe", Forge),
        ("operator.note", Store),
    ]
};
