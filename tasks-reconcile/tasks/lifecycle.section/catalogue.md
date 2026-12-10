#### `lifecycle.section` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_LIFECYCLE_SECTION_SECS`; early wake on `lifecycle/`, the tsd families `cert-pass` and `round-attribution`, and `world/state`; a timer a republish period (14 minutes) after a publish, or when the section's named age reaches it

**Reads:** Nothing itself: the store decides

**Writes or publishes:** Asks the store to publish its `lifecycle` section (a probe, since the store gates the write itself)

**Library:** `deciders::lifecycle_section` (the decision); `spira-store` (the runner)

**On failure:** The store answers `published: false` when its own floor has not elapsed. A failed or lost publish is asked again a cadence on. The section goes stale after its maximum age if the task stops.
