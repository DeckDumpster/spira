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
            signal: &[],
            boot: ForgeHook::boot,
            cadence_ms: |s| s.sweep_secs() * 1000,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[FUNNEL_RETURNED, WATCH_PUBLISH],
            runners: &[(FUNNEL_RETURNED, |e, _, _| e.funnel_returned())],
            keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]],
            build: |_| ForgeHook.registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("forge-hook.funnel-returned", Host),
    ]
};
