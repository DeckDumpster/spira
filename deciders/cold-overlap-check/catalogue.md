#### `cold-overlap-check` (CORE)

**Trigger:** A sampler of two minutes; a `host/pressure` sample or a unit's end

**Reads:** The `cold-overlap.read` fact of `source-disk`: io PSI and how many cold builds hold the cold-build pool

**Writes or publishes:** Condition `incident:pressure-cold-overlap` while two or more cold builds run under io pressure, cleared when they do not (`sentinel-pass.condition`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the read)

**On failure:** A source that did not answer, or pressure or the pool it could not read, raises and clears nothing; the next wake reads again.
