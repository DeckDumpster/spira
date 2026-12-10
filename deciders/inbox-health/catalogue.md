#### `inbox-health` (CORE)

**Trigger:** Cadence of 300 s, or the moment a degraded row has been degraded for `SPIRA_NOTIFY_AGE`

**Reads:** Each `extern` row's unit state and health assertion, and the halt marker, from the `health` fact of `source-watchers`

**Writes or publishes:** An offer of each long-degraded row to `inbox-sop`; then, for what no standard procedure handled, one operator ask, stamped with its fingerprint once the ask is accepted. A halted world clears the clocks and asks nothing.

**Library:** `deciders` (the decision); `watcher-pure` (the ask's words); `source-watchers` (the read and the ask)

**On failure:** A program that exited or did not answer in 5 s fails that message by name; nothing is asked and the next look is a cadence later. An ask that was refused leaves the stamp unset, so the next pass asks again.
