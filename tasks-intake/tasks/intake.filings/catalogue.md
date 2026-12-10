### `intake.filings` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_INTAKE_FILINGS_SECS`; early wake on `lifecycle/`

**Reads:** Each host in `SPIRA_FILINGS_HOSTS` over a remote shell: the files in its outbox, through `worker-host`, which also acknowledges them

**Writes or publishes:** A builder bead per filing, or an appended section on an open one; then moves the file to the host's acknowledged directory; alarm condition on `watch/intake.filings/<host>`

**Library:** `filings-collect`; the decision is the `intake-filings` decider, which reads the store's live items as a declared fact to tell whether a carried bead is open

**On failure:** The order file, record, acknowledge, forget makes each step repeatable. A filing that keeps failing to parse alarms once per file. With no host configured every tick is a no-op.
