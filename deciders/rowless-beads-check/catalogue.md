#### `rowless-beads-check` (CORE)

**Trigger:** No period. A change under `lifecycle/` or `planning/`, and one wake when a missing bead has stood `SPIRA_ROWLESS_SUSTAIN_SECS`

**Reads:** The `rowless.read` fact of `source-disk`: the open beads, among those the decider's plan names, with no lifecycle row

**Writes or publishes:** Nothing; the read pushes `spira_rowless_open_items`, which the `spira-rowless-items` rule reads

**Library:** `deciders` (the decision), `host-checks-wire` (the turn); `source-disk` (the store calls)

**On failure:** A source that did not answer, or a store that did not, keeps the last sweep; the next wake sweeps again.
