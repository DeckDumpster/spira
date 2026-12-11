### `reflect-judge` (CORE)

**Trigger:** A change under `lifecycle/`, `planning/` or `readiness/`

**Reads:** The live lifecycle rows, the open content rows and the claim view

**Writes or publishes:** `sentinel-pass.reflect` with the stuck plan bead ids, once per distinct stuck set

**Library:** `decider`

**On failure:** A read that could not be made judges nothing and keeps what was judged; the next wake reads again.
