### `asks` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_SECS`; early wake on `planning/`, `lifecycle/` and the wiki's design directories

**Reads:** Open asks, the states of the items they name, and the status of the design pages (`design-asks.observe` of `worker-host`)

**Writes or publishes:** Condition on `watch/asks/<ask>-<hash>`; closes nothing

**Library:** `deciders` (the decision and the page listing's message); `worker-host` (the page read)

**On failure:** A read that failed changes nothing and the conditions already held stay.
