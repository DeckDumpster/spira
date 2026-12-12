### `call-wanted` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`, and the end of the next deferral

**Reads:** The claim view

**Writes or publishes:** `call.wanted` on `sentinel-call`'s stream with `{"plan_ready": n}`, while plan beads are ready

**Library:** `decider`

**On failure:** A claim view that could not be read emits nothing; the next wake reads again.
