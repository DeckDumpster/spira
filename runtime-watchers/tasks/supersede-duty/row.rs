use std::marker::PhantomData;

use task_kernel::{Reads, Task};

use crate::*;

use super::*;

pub struct TaskRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host> TaskRow<S, E> {
    pub const TASK: Task<S, E> =         Task {
            name: NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "readiness/"],
                looks: &["locks/lifecycle/", "planning/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: SupersedeDuty::boot,
            cadence_ms: |s| s.watchers().tasks.supersede_duty.interval_ms,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                OBSERVE,
                ACT,
                WATCH_PUBLISH,
            ],
            runners: &[
                (OBSERVE, |e, _, s| {
                    let asked: Asked =
                        serde_json::from_str(&s.input).unwrap_or_default();
                    e.watch_track(&asked.watch);
                    e.supersede_snapshot(&serde_json::to_string(&asked.known).unwrap_or_default())
                }),
                (ACT, |e, _, s| e.supersede_act(&s.input)),
            ],
            keys: &[&["SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS"]],
            build: |s| s.watchers().tasks.supersede_duty.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("supersede-duty.act", Store),
        ("supersede-duty.observe", Store),
    ]
};
