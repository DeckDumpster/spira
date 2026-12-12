#### `report` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`; the moment a reading crosses its threshold with no write; a change to the run directory's `gate.log`, `dwarf-ledger.log` or `lapsed.swept`, or to the world's halt or drain files

**Reads:** The whole sweep's readings, the `sweep.report` fact of `source-tower`

**Writes or publishes:** The sweep retained on `persona/ops/pass` (wanted with its prompt, or nominal once), the lapse marker, and one line of `watchtower.log` for a sweep that is not nominal

**Library:** `deciders` (the decision); `tower-readings` (the readings and the report text); `source-tower` (the read, the publish and the log)

**On failure:** A halted world says no sweep. A source that did not answer says nothing and the next wake reads again. A nominal line the intake did not take is said again at the next wake.
