### `skuld-drafts`

**Trigger:** Store change under `lifecycle/`, `planning/` only

**Reads:** Each bead with an event since the carried revision, and each request already held: lifecycle state, then title, priority, labels and draft dispositions

**Writes or publishes:** Condition on `watch/skuld-drafts/<request>` while the request is DONE with a draft neither filed nor declined (`skuld-drafts.observe`); the line says when drafts await a steward verdict, and OVERDUE once `SPIRA_STEWARD_DEADLINE_SECS` has passed since they were ready

**Library:** none (store through `World`)

**On failure:** The first pass takes the head as its baseline; a request that cannot be read keeps its condition.
