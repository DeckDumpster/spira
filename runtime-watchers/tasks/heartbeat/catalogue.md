#### `heartbeat` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_HEARTBEAT_SECS`

**Reads:** Nothing

**Writes or publishes:** An HTTP ping of `SPIRA_RUNTIME_HEARTBEAT_URL`

**Library:** `runtime`

**On failure:** With no URL the ping answers "no heartbeat url configured" and succeeds.
