### `queue-waiters` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`

**Reads:** The live lifecycle rows and the open content rows

**Writes or publishes:** For each bead whose waiting changes, the label added or removed and a `wait` hold or unhold (`store.call`)

**Library:** `decider`, `sentinel-pure`, `sentinel-rows`, `sentinel-wire`

**On failure:** Rows or beads that could not be read decide nothing; the next turn reads again.
