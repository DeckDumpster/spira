### `skuld-drafts`

**Trigger:** Store change under `lifecycle/`, `planning/` only; one minute as the minimum gap

**Reads:** Each bead with an event since the carried store revision, and each request already held: its lifecycle state, then, for each DONE one, its title, priority, labels and draft dispositions (`content show`, a read of the request's own)

**Writes or publishes:** Condition on `watch/skuld-drafts/<request>` while the request is DONE with a draft neither filed nor declined; the line says when drafts await a steward verdict, and OVERDUE once `SPIRA_STEWARD_DEADLINE_SECS` has passed since they were ready

**Library:** `decider`, with `drafts` for what became of each draft

**On failure:** The first look takes the head as its baseline; a request that cannot be read keeps its condition, and one that was not held keeps the revision from moving past it.
