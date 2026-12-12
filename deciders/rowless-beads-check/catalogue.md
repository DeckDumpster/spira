#### `rowless-beads-check` (CORE)

**Trigger:** No period. A change under `lifecycle/` or `planning/`

**Reads:** The `rowless.read` fact of `source-disk`: the open beads, among those the decider's plan names, with no lifecycle row

**Writes or publishes:** Condition `incident:lifecycle-rowless-beads` while any stand past the sustain, cleared when a sweep finds none (`sentinel-pass.condition`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the store calls)

**On failure:** A source that did not answer, or a store that did not, raises and clears nothing and keeps the last sweep; the next wake sweeps again.
