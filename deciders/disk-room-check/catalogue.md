#### `disk-room-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `disk.read` fact of `source-disk`: each watched path's device and room

**Writes or publishes:** Conditions `incident:pressure-disk-free-<path>` below the floor and `incident:pressure-disk-fill-<path>` filling within the window, cleared when they do not stand (`sentinel-pass.condition`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the read)

**On failure:** A source that did not answer, or no watched path readable, raises and clears nothing; the next wake reads again.
