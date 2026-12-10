#### `watch.backup_age` (e)

**Trigger:** 900 s

**Reads:** Backup and restore-drill stamp files under `<run>` for each content database and the control store, through `worker-host`

**Writes or publishes:** A mail alert on a state change (signal plane)

**Library:** `mail`

**On failure:** No destination or no database configured reads as nothing to watch. An unchanged state sends nothing.
