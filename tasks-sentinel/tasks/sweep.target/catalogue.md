### `sweep.target` (a)

**Trigger:** 120 s

**Reads:** Free disk under the worktree root, idle build-output directories, stale foreign-cache run directories, hand-built targets under `SPIRA_HAND_TARGET_ROOTS`

**Writes or publishes:** Removes idle build output oldest first while below the floor; removes stale foreign runs and idle hand-built targets every tick

**Library:** `testenv`

**On failure:** Each removal re-checks at run time that the target is still idle and unheld. Failures are not heard; the next tick observes again. It runs while the world is halted.
