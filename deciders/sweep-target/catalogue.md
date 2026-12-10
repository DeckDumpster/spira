### `sweep.target` (a)

**Trigger:** A change to the worktree root, a hand-built root or a foreign-cache run directory; the time the soonest thing still to go stale does; `sweep.target.tick` at least two minutes apart

**Reads:** Free disk under the worktree root, each idle worktree's build output, the stale foreign-cache runs and the hand-built targets (`sweep.target.observe` of `worker-housekeeping`)

**Writes or publishes:** Removes a stale foreign-cache run, a hand-built target unwritten past its threshold, and, below the disk floor, the oldest idle build output until the deficit is covered

**Library:** `deciders` (the decision and the messages to the program); `worker-housekeeping` (the reads and the removals, over `testenv`)

**On failure:** A failed or timed-out request changes nothing: the next wake observes again. Each removal re-checks at run time that its target is still idle and not busy.
