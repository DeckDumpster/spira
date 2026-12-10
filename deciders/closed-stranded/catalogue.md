#### `closed-stranded` (CORE)

**Trigger:** Cadence 30 minutes; a change under `lifecycle/`, `planning/` or `readiness/`; the moment the program says a reading crosses its threshold

**Reads:** The `counters` reading of `source-tower`, with the references the intake holds an alarm for

**Writes or publishes:** An alarm on `alarm/<reference>` for a branch of a closed bead left unreaped at least `SPIRA_CLOSED_STRANDED_WARN_H` hours, cleared when the reading positively ends

**Library:** `deciders` (the decision); `tower-readings` (the readings and the finding); `source-tower` (the read and the alarm)

**On failure:** A halted world raises and clears nothing. A source that did not answer leaves what is held and the next wake reads again.
