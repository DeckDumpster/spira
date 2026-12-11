# sweep.tsd

Retention for `run/tsd/`. A wake (a change in the directory, the moment a
family's oldest row is a day past its bound) asks `worker-housekeeping` for each family's oldest row and
the pinned retention. A family whose oldest row is a full day older than its bound (the configured days, never
below its readers' window) is pruned, so a file is rewritten about once a day, by a request of its own, keyed by family and cutoff. One
prune in flight stops a later pass from asking another, and each answer, whatever it was, takes
its family out of the flight. There is no guard: retention runs while the world is halted. The next
wake is the moment the soonest family is a day past its bound, and two runs are never closer than `SPIRA_RUNTIME_SWEEP_TSD_SECS`. `src/lib.rs` is
the decision; the runners in `worker-housekeeping` read and rewrite the files.
