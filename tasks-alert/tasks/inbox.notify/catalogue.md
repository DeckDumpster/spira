#### `inbox.notify` (e)

**Trigger:** 300 s

**Reads:** Every watcher log row and its read cursor, each row's health assertion, unit states, mail health

**Writes or publishes:** An operator alert when events reached no reader or a watcher stopped producing (signal plane); a standard-procedure match, its tool as a transient unit, the applied record, and a note to the Concierge (signal plane)

**Library:** `watchd`, `sop`

**On failure:** A refused send leaves the stamp unset, so the next pass asks again. The same procedure is not run a third time for one row. A mail-health read that cannot check fails the probe.
