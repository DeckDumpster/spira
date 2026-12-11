# sweep.tsd

Retention for `run/tsd/`. A wake (the calendar slot, a change in the directory, the moment a
family's oldest row passes its bound) asks `worker-housekeeping` for each family's oldest row and
the pinned retention. A family whose oldest row is older than its bound (the configured days, never
below its readers' window) is pruned by a request of its own, keyed by family and cutoff. One
prune in flight stops a later pass from asking another, and each answer, whatever it was, takes
its family out of the flight. There is no guard: retention runs while the world is halted. The next
wake is the earlier of the next calendar slot and a second past the soonest bound. `src/lib.rs` is
the decision; the runners in `worker-housekeeping` read and rewrite the files.
