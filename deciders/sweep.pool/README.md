# sweep.pool

Owns the space of the build-directory pool. A release leaves a marker under `<base>/.released`, and
the disk row's prune leaves a low-space one; either wakes the task, as does the end of a host round.
It asks `worker-housekeeping` for one pass (`spira_config::build_dir::pool::sweep`): trim what was
released, delete surplus, unregistered and over-budget idle folders, and state when there is no room.
A pass does nothing while a landing round is building. There is no period. `src/lib.rs` is the
decision.
