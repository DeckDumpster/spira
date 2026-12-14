#### `report` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`; the moment a reading crosses its threshold with no write; a change to the run directory's `gate.log`, `dwarf-ledger.log` or `lapsed.swept`, or to the world's halt or drain files

**Reads:** The whole sweep's readings, the `sweep.report` fact of `source-tower`

**Writes or publishes:** One line of `watchtower.log` and the lapse marker, for a sweep that is not nominal

**Library:** `deciders` (the decision); `tower-readings` (the readings and the escalations they raise); `source-tower` (the read and the log)

**On failure:** A halted world writes nothing. A source that did not answer writes nothing and the next wake reads again.
