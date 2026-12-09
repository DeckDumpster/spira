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
            boot: TopicFeedWatch::boot,
            cadence_ms: |_| 0,
            files: |s| watched(s.run_dir()),
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[ACTIVATING, WATCH_PUBLISH],
            runners: &[(ACTIVATING, |e, _, _| {
                activating(e.run_dir())
            })],
            keys: &[],
            build: |_| TopicFeedWatch.registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("topic-feed.activating", Host),
    ]
};
