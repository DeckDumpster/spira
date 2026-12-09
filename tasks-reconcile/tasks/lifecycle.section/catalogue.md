#### `lifecycle.section` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_LIFECYCLE_SECTION_SECS`; early wake on `lifecycle/`

**Reads:** Nothing itself: the store decides

**Writes or publishes:** Asks the store to publish its `lifecycle` section (a probe, since the store gates the write itself)

**Library:** `spira-store`

**On failure:** The store answers `published: false` when its own floor has not elapsed. The section goes stale after its maximum age if the task stops.
