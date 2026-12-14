### `steward-change`

**Trigger:** Store change under `lifecycle/`, `planning/` only

**Reads:** Every SUBMITTED, CERTIFIED and IN_DELIVERY row the brief at its tip selects, and each landed item among what changed or is still owed: steward facts, title, priority, repo

**Writes or publishes:** Files a steward pass per selected tip (`steward-change.act`); condition on `watch/steward-change/<item>` for a tip that stays unreadable; records each selected landing with whether it had captures

**Library:** `deciders::steward_change` (the decider; the lifecycle reads are its declared store reads); `git` for the brief and the diff in the observe, which `worker-git` runs

**On failure:** Nothing is held and no landing path asks this row or its facts. A missing verdict is only a missing note. An unreadable tip is reported once it has stood past `SPIRA_RECONCILER_GRACE_SECS` and its deadline has passed.
