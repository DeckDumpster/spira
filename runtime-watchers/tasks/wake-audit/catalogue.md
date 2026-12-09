#### `wake-audit` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_SECS`; `wake.sweep_found` from the engine

**Reads:** The engine's reports of runs that found work on the sweep alone, which means a wake was missed

**Writes or publishes:** An event on `watch/wake-audit/event`, once per cause per process: the store source lost a change, or a row's declared reads did not cover what it decides from

**Library:** none

**On failure:** It has no effect of its own besides the publish.
