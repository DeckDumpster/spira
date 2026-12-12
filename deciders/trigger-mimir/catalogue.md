### `trigger.mimir` (f)

**Trigger:** No period. A change under `planning/` or `lifecycle/`, a landing ref, `world/state` and `persona/mimir/pass`; arms the end of the gap between passes

**Reads:** The store: elapsed time, landings and invalid-closed rows since the last retrospective

**Writes or publishes:** One retrospective bead for the Mimir rune with its lifecycle row

**Library:** `mimir-trigger`; the decision is the `trigger-mimir` decider, which decides from the look (`trigger.mimir.observe`) and carries the last pass and the newest filing

**On failure:** As `trigger.groom`, with its own rule: files when the time since the last pass reaches `SPIRA_MIMIR_MAX_GAP_SECONDS`, or landings since then reach `SPIRA_MIMIR_LANDING_INTERVAL`, or any invalid-closed row exists.
