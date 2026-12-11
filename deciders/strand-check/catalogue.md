#### `strand-check` (CORE)

**Trigger:** A lifecycle, planning or readiness row that moves, a land ref that moves, a change in the run directory's `hold-diagnosis`, the end of the first snooze or deferral, the end of a capacity pause, the end of an unescalated episode's grace, the lapse of a diagnosis a stranded row waits on, and a retry a cadence after an escalation or alarm that failed; at most once a sentinel cadence (two minutes)

**Reads:** The `classified` fact of `source-strand`: strand's classification of every partition, whether unrostered beads were looked for, and the snooze, pause and diagnosis times

**Writes or publishes:** `content recompute-blocked` through `store.call` for a `stale-blocked` row; `strand.escalate` of a row past `SPIRA_STRAND_GRACE` (a diagnosis or the operator alert); `strand.alarm` to raise, hold and clear an unrostered episode's retained alarm; `strand.ended` to close an ended episode's diagnosis case; `strand.record` of the standing episodes, all run by `source-strand`

**Library:** `deciders` (the decision); `strand` and `source-strand` (the read and the runners)

**On failure:** A source that is down, or a classification it cannot read, acts on nothing and keeps what it carries; it reads again a cadence later. An escalation or alarm that fails is not marked, and the next read asks again.
