#### `idle-while-ready` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`; the moment the program says a reading crosses its threshold; a change to the run directory's `dwarf-ledger.log` or to the world's halt or drain files

**Reads:** The `idle` reading of `source-tower`, with the references the intake holds an alarm for

**Writes or publishes:** An alarm on `alarm/<reference>` for a rune with ready work whose last calls all came back idle, cleared when the reading positively ends

**Library:** `deciders` (the decision); `tower-readings` (the readings and the finding); `source-tower` (the read and the alarm)

**On failure:** A halted world raises and clears nothing. A source that did not answer leaves what is held and the next wake reads again.
