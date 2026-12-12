#### `gate-silent` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`; the moment the program says a reading crosses its threshold; a change to the run directory's `gate.log` or to the world's halt or drain files

**Reads:** The `gate` reading of `source-tower`, with the references the intake holds an alarm for

**Writes or publishes:** An alarm on `alarm/<reference>` for gate jobs waiting unclaimed in the gate queue past the silence window, cleared when the reading positively ends

**Library:** `deciders` (the decision); `tower-readings` (the readings and the finding); `source-tower` (the read and the alarm)

**On failure:** A halted world raises and clears nothing. A source that did not answer leaves what is held and the next wake reads again.
