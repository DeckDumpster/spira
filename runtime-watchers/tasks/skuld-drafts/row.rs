use std::marker::PhantomData;

use task_kernel::{Reads, Task};

use crate::*;

use super::*;

pub struct TaskRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host> TaskRow<S, E> {
    pub const TASK: Task<S, E> =         Task {
            name: NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "planning/"],
                looks: &["locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: SkuldDrafts::boot,
            cadence_ms: |_| CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[OBSERVE, WATCH_PUBLISH],
            runners: &[(OBSERVE, |e, _, s| {
                let asked: Asked = serde_json::from_str(&s.input).unwrap_or_default();
                e.watch_track(if asked.watch.is_empty() {
                    &s.input
                } else {
                    &asked.watch
                });
                e.skuld_drafts_snapshot(&s.input)
            })],
            keys: &[&["SPIRA_SKULD_LABEL", "SPIRA_STEWARD_DEADLINE_SECS"]],
            build: |_| SkuldDrafts.registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("skuld-drafts.observe", Store),
    ]
};
