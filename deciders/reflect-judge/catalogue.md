### `reflect-judge` (CORE)

**Trigger:** A change under `lifecycle/`, `planning/` or `readiness/`, and its wake one cooldown after a judgement

**Reads:** The live lifecycle rows, the open content rows and the claim view

**Writes or publishes:** `sentinel-pass.reflect` with the stuck plan bead ids, at most once in `SPIRA_INFERENCE_EVERY`

**Library:** `decider`

**On failure:** A read that could not be made judges nothing and leaves the cooldown as it was; the next wake reads again.
