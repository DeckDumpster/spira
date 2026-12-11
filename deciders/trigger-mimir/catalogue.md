### `trigger.mimir` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_TRIGGER_MIMIR_SECS`; early wake on `planning/`; `persona/mimir/pass`

**Reads:** The store: elapsed time, landings and invalid-closed rows since the last retrospective

**Writes or publishes:** One retrospective bead for the Mimir rune with its lifecycle row

**Library:** `mimir-trigger`; the decision is the `trigger-mimir` decider, which decides from the look (`trigger.mimir.observe`) and carries the last pass and the newest filing

**On failure:** As `trigger.groom`, with its own rule: files when the time since the last pass reaches `SPIRA_MIMIR_MAX_GAP_SECONDS`, or landings since then reach `SPIRA_MIMIR_LANDING_INTERVAL`, or any invalid-closed row exists.
