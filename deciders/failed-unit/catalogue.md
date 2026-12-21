#### `failed-unit` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`, a unit's end, and a change to the world's halt or drain files or the held alarms

**Reads:** The `sweep.failed-units` fact of `source-tower`: the failed units and the references the intake holds an alarm for

**Writes or publishes:** Clears of held alarms that have ended or that nothing raises any more

**Library:** `deciders` (the decision); `tower-readings` (the readings); `source-tower` (the read and the clear)

**On failure:** A halted world clears nothing. A unit list that could not be read clears no failed unit. A source that did not answer leaves what is held and the next wake reads again.
