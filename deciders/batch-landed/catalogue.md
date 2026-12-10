### `batch-landed` (CORE)

**Trigger:** A change under `batches/`, and its own wake at the reconciler backstop

**Reads:** The store's green batches (`batches/`, with `deliveries/` and `planning/` read by the list's per-member joins); `source-reconciler.ancestry.read` for whether each head is on its landing ref

**Writes or publishes:** `spira-lc land` of one batch, through `store.call`; an incident `reconciler:batch-landed`

**Library:** `decider`

**On failure:** A list or ancestry read that cannot be answered is an unknown reading, handed to an incident once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; a source that is down steps nothing.
