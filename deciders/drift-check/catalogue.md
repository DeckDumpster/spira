#### `drift-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `drift.read` fact of `source-disk`: the checkout target and whether it is a release directory, the checkout, unit and bulk-disk probes' verdicts, whether `unit-drift` is suspended, and the held alarms

**Writes or publishes:** Incidents `incident:checkout-drift`, `incident:unit-drift` and `incident:bdi-drift` while each drift stands, and `incident:drift-unreadable-<class>` after three passes without a verdict, each cleared when it ends (`sentinel-pass.alarm`)

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer raises and clears nothing and keeps its counts; the next wake reads again.
