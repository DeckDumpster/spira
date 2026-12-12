#### `content-drift-check` (CORE)

**Trigger:** No period. A change under `lifecycle/` or `planning/`

**Reads:** The `content-drift.read` fact of `source-disk`: a `reconcile-content` dry run since the last seq read, and the beads it would close

**Writes or publishes:** Condition `incident:lifecycle-content-drift` while the drift is past its slack for the sustain, cleared when it is not (`sentinel-pass.condition`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the store call)

**On failure:** A source that did not answer, or a store that did not, raises and clears nothing and keeps the last read; the next wake reads again.
