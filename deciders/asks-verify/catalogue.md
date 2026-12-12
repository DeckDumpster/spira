#### `asks.verify` (b)

**Trigger:** A poll every `SPIRA_RUNTIME_ASKS_VERIFY_SECS` while an ask is open; a change under `planning/` or `lifecycle/`

**Reads:** Open asks carrying a verify command, as a declared fact; epics wrongly carrying the ask label; the lifecycle state of the work beads a closed ask names

**Writes or publishes:** Runs each command as a child shell under `SPIRA_VERIFY_TIMEOUT` in `worker-host`; on success closes the ask and withdraws it from its work bead; condition on `watch/asks.verify/<id>` for a mislabelled epic

**Library:** the decider in `deciders/asks-verify`; `spira-store`, `mail` for the runners

**On failure:** A command that fails or times out leaves the ask open. An already closed ask or a terminal work bead is a quiet no-op.
