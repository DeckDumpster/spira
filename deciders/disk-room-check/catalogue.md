#### `disk-room-check` (CORE)

**Trigger:** A sampler of two minutes

**Reads:** The `disk.read` fact of `source-disk`: each watched path's device and room

**Writes or publishes:** Condition `incident:pressure-disk-free-<path>` below the floor, cleared when it does not stand (`sentinel-pass.condition`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the read)

**On failure:** A source that did not answer, or no watched path readable, raises and clears nothing; the next wake reads again.
