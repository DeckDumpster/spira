### `queue-lock-age` (CORE)

**Trigger:** Its own wake at the reconciler backstop

**Reads:** `source-host.queue-locks.read`: each held queue lock and the newer mtime of it and its heartbeat

**Writes or publishes:** an incident `reconciler:queue-lock-age` for a gap standing past the grace

**Library:** `decider`

**On failure:** A reading `source-host` did not answer is handed to an incident `reconciler:queue-lock-age` once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; the next wake reads again.
