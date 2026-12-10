#### `release-store-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `release-store.read` fact of `source-disk`: how many release trees the store holds

**Writes or publishes:** Condition `incident:release-store-growth` while the store is over its keep and slack, cleared when it is not (`sentinel-pass.condition`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the read)

**On failure:** A source that did not answer, or a store it could not count, raises and clears nothing; the next wake reads again.
