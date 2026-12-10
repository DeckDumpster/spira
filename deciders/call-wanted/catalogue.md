### `call-wanted` (CORE)

**Trigger:** A change under `lifecycle/`, `planning/` or `readiness/`, and its own wake every two minutes

**Reads:** The claim view

**Writes or publishes:** `call.wanted` on `sentinel-call`'s stream with `{"plan_ready": n}`, while plan beads are ready

**Library:** `decider`

**On failure:** A claim view that could not be read emits nothing; the next wake reads again.
