### `steward-change`

**Trigger:** Store change under `lifecycle/`, `planning/` only

**Reads:** Every SUBMITTED, CERTIFIED and IN_DELIVERY row the brief at its tip selects, and each landed item among what changed or is still owed: steward facts, title, priority, repo

**Writes or publishes:** Files a steward pass per selected tip (`steward-change.act`); condition on `watch/steward-change/<item>` once `SPIRA_STEWARD_DEADLINE_SECS` passes with no verdict; records each selected landing with whether it had captures

**Library:** `deciders::steward_change` (the decider; the lifecycle reads are its declared store reads); `git` for the brief and the diff in the observe, which `worker-git` runs

**On failure:** An express, operator-filed or hand-landed item is passed after LANDED and never held; the landing paths, not this task, keep a tip out. An unreadable tip is reported once it has stood past `SPIRA_RECONCILER_GRACE_SECS` and its deadline has passed.
