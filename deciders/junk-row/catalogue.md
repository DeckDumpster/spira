### `junk-row` (CORE)

**Trigger:** Store change under `lifecycle/`; the reconciler backstop

**Reads:** READY lifecycle rows, and `content list --id` for the ids the last turn saw

**Writes or publishes:** `spira-lc drop <id>` for the first READY row with no bead; an incident `reconciler:junk-row` for a gap its steps do not close

**Library:** `decider`

**On failure:** A read the store could not answer is handed to an incident once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; the next wake reads again.
