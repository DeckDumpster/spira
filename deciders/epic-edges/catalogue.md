### `epic-edges` (CORE)

**Trigger:** Store change under `planning/`; the reconciler backstop

**Reads:** The open epics, and the edges that depend on the epics the last turn saw

**Writes or publishes:** `spira-lc content dep remove` then `dep add --type parent-child` for the first `blocks` edge onto an open epic; an incident `reconciler:epic-edges` for a gap its steps do not close

**Library:** `decider`

**On failure:** A read the store could not answer is handed to an incident once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; the next wake reads again.
