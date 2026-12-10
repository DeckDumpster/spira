### `queue-mergeable` (CORE)

**Trigger:** A change under `batches/`, and its own wake at the reconciler backstop

**Reads:** The store's certified items; `source-reconciler.merges.read` for whether each branch merges onto its base

**Writes or publishes:** `reconciler.queue.eject` of one branch, run by `source-reconciler`; an incident `reconciler:queue-mergeable`

**Library:** `decider`

**On failure:** A merge read that cannot be answered is an unknown reading, handed to an incident once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; a source that is down steps nothing.
