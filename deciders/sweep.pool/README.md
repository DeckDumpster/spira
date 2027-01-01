# sweep.pool

Owns the space of the build-directory pool. A release leaves a marker under `<base>/.released`, and
the disk row's prune leaves a low-space one; either wakes the task, as does the end of a host round.
It asks `worker-housekeeping` for one pass (`spira_config::build_dir::pool::sweep`): trim what was
released, delete surplus, unregistered and over-budget idle folders, and state when there is no room.
A pass trims, sizes and deletes nothing while a landing round is building; it still refreshes or
withdraws what it has said about room. While it says there is none, `source-host.disk.read` leaves a
low-space marker on each of the `disk` row's looks, since space can come back with no other event.
The task has no period of its own. `src/lib.rs` is the
decision.
