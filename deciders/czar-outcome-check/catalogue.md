#### `czar-outcome-check` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`; arms the instant a bead next turns overdue, and a settle

**Reads:** The czar-trigger beads open or closed inside the lookback window and their lifecycle states from the store, and the `alarms.held` fact of `source-disk`

**Writes or publishes:** Incidents `incident:czar-unclaimed-<id>` and `incident:czar-not-cleared-<id>`, cleared when the condition ends (`sentinel-pass.alarm`)

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or a store read that failed, raises and clears nothing; the next wake reads again.
