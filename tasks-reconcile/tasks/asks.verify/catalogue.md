#### `asks.verify` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_ASKS_VERIFY_SECS`; early wake on `planning/`, `lifecycle/`

**Reads:** Open asks carrying a verify command; epics wrongly carrying the ask label

**Writes or publishes:** Runs each command as a child shell under `SPIRA_VERIFY_TIMEOUT` in `worker-host`; on success closes the ask and withdraws it from its work bead; condition on `watch/asks.verify/<id>` for a mislabelled epic

**Library:** `spira-store`, `mail`

**On failure:** A command that fails or times out leaves the ask open. An already closed ask or a terminal work bead is a quiet no-op.
