#### `dolt-drop-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `dolt-log.read` fact of `source-disk`: the dolt log's client-drop warnings by minute, the release activation spans, the burst limits and the held alarms

**Writes or publishes:** Incident `incident:dolt-client-drop-burst` while a burst stands, cleared when it ends (`sentinel-pass.alarm`)

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or no log, raises and clears nothing; the next wake reads again.
