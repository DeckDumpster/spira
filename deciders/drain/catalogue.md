#### `drain` (CORE)

**Trigger:** Cadence 30 minutes; a change under `lifecycle/`, `planning/` or `readiness/`; the moment the program says a reading crosses its threshold; while the world is draining, 24 hours after the last wake

**Reads:** The `drain` reading of `source-tower`

**Writes or publishes:** The `drain-check` request, while the world is draining

**Library:** `deciders` (the decision); `tower-readings` (the readings); `source-tower` (the read and the drain check)

**On failure:** A halted world asks for no drain check. A source that did not answer leaves the next wake to read again.
