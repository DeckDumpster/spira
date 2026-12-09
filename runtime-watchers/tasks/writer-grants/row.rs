use std::marker::PhantomData;

use task_kernel::{Reads, Task};

use crate::*;
use std::path::PathBuf;

use super::*;

pub struct TaskRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host> TaskRow<S, E> {
    pub const TASK: Task<S, E> =         Task {
            name: NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: WriterGrants::boot,
            cadence_ms: |s| s.watchers().tasks.writer_grants.interval_ms,
            files: writer_grants_files::<S>,
            units: |_| vec![],
            forge: &[],
            topics: &[
                spira_pub::topics::SERVE_LC,
                spira_pub::topics::WRITER_GRANTS,
            ],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[OBSERVE, WATCH_PUBLISH],
            runners: &[(OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.writer_grants_snapshot()
            })],
            keys: &[&["SPIRA_RUNTIME_WRITER_GRANTS_SECS"]],
            build: |s| s.watchers().tasks.writer_grants.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("writer-grants.observe", Store),
    ]
};

/// The release's activation lock, closed when an activation ends.
fn writer_grants_files<S: Config>(s: &S) -> Vec<PathBuf> {
    vec![s.run_dir().join("release").join(release::waiting::RECORD)]
}
