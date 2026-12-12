### `recompute-blocked` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/`, and the end of the next deferral

**Reads:** The live lifecycle rows, the open content rows and the claim view

**Writes or publishes:** `sentinel-pass.recompute_blocked`, once for each change of the starved plan's ready, working and open counts

**Library:** `decider`

**On failure:** A read that could not be made decides nothing and leaves what is carried; a failed recompute is not asked again for the same counts.
