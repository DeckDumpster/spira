#### `failing-units-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `failed-units.read` fact of `source-disk`: the failed units, and the run of each of them and of each unit it is tallying

**Writes or publishes:** Condition `incident:failed-unit-<unit>` once a unit has failed the configured number of consecutive runs, cleared when it stops failing (`sentinel-pass.condition`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the read)

**On failure:** A source that did not answer, or a unit manager it could not ask, raises and clears nothing and keeps the tally; the next wake reads again.
