#### `idle-while-ready` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`; a change to the run directory's `dwarf-ledger.log` or to the world's halt or drain files; while a rune is found idle, 24 hours after the last wake

**Reads:** The `idle` reading of `source-tower`

**Writes or publishes:** Nothing; taking the reading pushes `spira_rune_idle_ready`

**Library:** `deciders` (the decision); `tower-readings` (the fact); `source-tower` (the read)

**On failure:** A source that did not answer leaves the next wake to read again.
