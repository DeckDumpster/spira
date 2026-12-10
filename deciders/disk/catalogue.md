### `disk` (CORE)

**Trigger:** Its own wake at the reconciler backstop

**Reads:** `source-host.disk.read` for the configured paths: free percent of each, and which is the store's

**Writes or publishes:** `host.disk.prune` or `host.store.gc`, run by `source-host`; an incident `reconciler:disk`

**Library:** `decider`

**On failure:** A reading `source-host` did not answer is handed to an incident `reconciler:disk` once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; the next wake reads again.
