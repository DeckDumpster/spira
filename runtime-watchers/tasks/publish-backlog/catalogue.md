### `publish-backlog` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_PUBLISH_BACKLOG_SECS`, plus a recheck timer

**Reads:** Per `queue.local` repository: commits the forge has not seen and the age of the first

**Writes or publishes:** Condition on `watch/publish-backlog/<repo>` while over the count or age limit, or while it cannot measure

**Library:** none (git through `World`)

**On failure:** A tick that cannot measure says so once. Only a crossing is announced.
