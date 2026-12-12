#### `lifecycle.section` (b)

**Trigger:** A heartbeat of 14 minutes; a change under `lifecycle/`, the tsd families `cert-pass` and `round-attribution`, and `world/state`; a timer when the section's named age reaches it. At least `SPIRA_RUNTIME_LIFECYCLE_SECTION_SECS` between two wakes

**Reads:** Nothing itself: the store decides

**Writes or publishes:** Asks the store to publish its `lifecycle` section (a probe, since the store gates the write itself)

**Library:** `deciders` (the decision); the scheduler (the store call)

**On failure:** The store answers `published: false` when its own floor has not elapsed. A failed or lost publish is asked again after the minimum gap. The section goes stale after its maximum age if the task stops.
