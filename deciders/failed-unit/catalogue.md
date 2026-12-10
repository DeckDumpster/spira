#### `failed-unit` (CORE)

**Trigger:** Cadence 30 minutes; a change under `lifecycle/`, `planning/` or `readiness/`; the moment a failed run reaches its warning age

**Reads:** The failed units of the unit manager with the invocation of the run that failed, the `sweep.failed-units` fact of `source-tower`, with the references the intake holds an alarm for

**Writes or publishes:** An alarm on `alarm/incident:failed-unit-<unit>` for a failed run that stood past the warning age, cleared when the unit is no longer listed

**Library:** `deciders` (the decision); `tower-readings` (the readings and the finding); `source-tower` (the read and the alarm)

**On failure:** A halted world raises and clears nothing. A unit list that could not be read neither raises nor clears. A source that did not answer leaves what is held and the next wake reads again.
