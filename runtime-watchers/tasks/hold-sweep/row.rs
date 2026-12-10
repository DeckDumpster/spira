use std::marker::PhantomData;

use task_kernel::{Reads, Task};

use crate::*;
use task_kernel::topics::SPIRA_BRANCH_TOPICS;

use super::*;

pub struct TaskRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host + HostBinding> TaskRow<S, E> {
    pub const TASK: Task<S, E> = Task {
        name: NAME,
        reads: Reads::Looks {
            wakes: &["lifecycle/", "readiness/", "planning/"],
            looks: &["locks/lifecycle/", "history/", "deliveries/", "asks/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| 0,
        files: |s| vec![spira_config::hold_diagnosis::dir(s.run_dir())],
        units: |_| vec![],
        forge: &[],
        topics: &[SPIRA_BRANCH_TOPICS],
        period: None,
        wake: task_kernel::wake::keep,
        effects: &[OBSERVE, RECORD, START, CASE, FILE, MAIL, decider::STORE_CALL],
        runners: &[
            (OBSERVE, |e, _, _| e.hold_sweep_observe()),
            (RECORD, |e, _, s| e.hold_sweep_record(&s.input)),
            (START, |e, _, s| e.hold_sweep_start(&s.input)),
            (CASE, |e, _, s| e.hold_sweep_case(&s.input)),
            (FILE, |e, _, s| e.hold_sweep_file(&s.input)),
        ],
        keys: &[
            &[
                "SPIRA_RUNES",
                "SPIRA_STRANDED_RUNNER_MIN_AGE",
                "SPIRA_LC_PASSWORD_FILE",
            ],
            ::reconciler::Config::KEYS,
        ],
        build: |s| {
            registration(s.watchers().tasks.hold_sweep.clone())
        },
    };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("hold-sweep.case", Host),
        ("hold-sweep.file", Host),
        ("hold-sweep.observe", Host),
        ("hold-sweep.record", Host),
        ("hold-sweep.start", Host),
    ]
};
