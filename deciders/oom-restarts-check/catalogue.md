#### `oom-restarts-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `oom.read` fact of `source-disk`: each restarting unit's restart count and latest result, and the hold window

**Writes or publishes:** Condition `incident:oom-killed-<unit>` while a unit was OOM-killed within the hold window, cleared once the window has passed (`sentinel-pass.condition`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the read)

**On failure:** A source that did not answer, or a unit manager it could not list, raises and clears nothing and keeps what it carries; the next wake reads again.
