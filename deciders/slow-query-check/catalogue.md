#### `slow-query-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `slow-query.read` fact of `source-disk`: the slow-query log past the carried offset, the retry budgets spent in the metrics store, and the held alarms

**Writes or publishes:** Incident `incident:slow-query`, cleared after an hour with nothing new (`sentinel-pass.alarm`)

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer raises and clears nothing, and the offset stays; the next wake reads again. A metrics store that could not be read leaves its mark and clears nothing.
