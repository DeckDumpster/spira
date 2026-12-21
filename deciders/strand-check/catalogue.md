#### `strand-check` (CORE)

**Trigger:** A lifecycle, planning or readiness row that moves, a land ref that moves, the end of the first snooze or deferral; at most once a sentinel cadence (two minutes)

**Reads:** The `classified` fact of `source-strand`: strand's classification of every partition, whether unrostered beads were looked for, and the snooze time

**Writes or publishes:** `content recompute-blocked` through `store.call` for a `stale-blocked` row; `strand.alarm` to clear a retained alarm an earlier release raised; `strand.record` of the standing episodes, all run by `source-strand`

**Library:** `deciders` (the decision); `strand` and `source-strand` (the read and the runners)

**On failure:** A source that is down, or a classification it cannot read, acts on nothing and keeps what it carries; it reads again at the next wake.
