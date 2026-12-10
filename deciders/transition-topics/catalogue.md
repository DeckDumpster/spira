### `transition-topics` (CORE)

**Trigger:** A change under `lifecycle/`, and its own wake at the reconciler backstop

**Reads:** The store's live records and the ended ones it followed (`lifecycle/`, with `planning/` and `readiness/` read by the list's per-record joins); `source-reconciler.states.read` for the retained `bead/<id>/state` values

**Writes or publishes:** `spira-lc republish-state` of one bead, through `store.call`; an incident `reconciler:transition-topics`

**Library:** `decider`

**On failure:** A broker that is not mirrored, or a read that fails, is an unknown reading, handed to an incident once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; a source that is down steps nothing.
