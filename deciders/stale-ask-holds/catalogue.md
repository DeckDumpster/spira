### `stale-ask-holds` (CORE)

**Trigger:** A change under `lifecycle/` or `planning/`, the age at which a hold goes stale, and its own wake every two minutes

**Reads:** The live lifecycle rows, the open content rows and the `liveness.read` fact of `source-disk`: whether each repository an unmapped-repo hold waits on now resolves

**Writes or publishes:** For each stale ask hold, one `AskWithdrawn` event and the removal of the ask label (`store.call`)

**Library:** `decider`, `sentinel-pure`, `sentinel-rows`, `sentinel-wire`

**On failure:** Rows, beads or a source that could not be read decide nothing; an event that lost the version race is refused by the store and the next turn reads the row again.
