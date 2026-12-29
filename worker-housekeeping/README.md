# worker-housekeeping

The worker program that runs housekeeping's outside work for the scheduler: worktree and branch
removal (`hel.sweep`, `hel.reap_terminal`, `hel.reap_stale`), disk sweeps (`sweep.target`,
`sweep.reclaim`, `sweep.tsd`, `sweep.archive`), the build-directory pool (`sweep.pool`: states a session's jobs and tests at once, and is the one place that
measures, trims and evicts it), mail archiving (`mail.tidy`) and the control
store's backup upload (`lc.ship`).

`program.json` names the effects it runs. A task requests one by its own name; the scheduler sends
it here as one message and turns the reply into the effect's outcome. A program that is not
running, or answers past the effect's deadline, fails the request naming the program.

Broker publishes, metric pushes and log appends under the run directory stay in the scheduler.
