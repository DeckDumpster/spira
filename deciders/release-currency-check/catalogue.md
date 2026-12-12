#### `release-currency-check` (CORE)

**Trigger:** No period. A change to the release directories or a unit's end

**Reads:** The `release-currency.read` fact of `source-disk`: the current release and the units off it, each with the release it started from

**Writes or publishes:** Condition `incident:release-stale-<unit>` once a unit has stood off the current release for the stale window, cleared when it is back on it (`sentinel-pass.condition`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the read)

**On failure:** A source that did not answer, or a release store or unit manager it could not read, raises and clears nothing; the next wake reads again.
