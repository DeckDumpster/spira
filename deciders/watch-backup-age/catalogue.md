#### `watch.backup_age` (e)

**Trigger:** 900 s; early wake on a change in the run directory or a store's drill directory, and when the first fresh stamp turns stale

**Reads:** Backup and restore-drill stamp files under `<run>` for each content database and the control store, through `worker-host`

**Writes or publishes:** A mail alert on a state change (signal plane)

**Library:** `deciders` (the decision); `worker-host` (the read); `worker-surfaces` (the mail)

**On failure:** No destination or no database configured reads as nothing to watch. An unchanged state sends nothing. A read that failed decides nothing.
