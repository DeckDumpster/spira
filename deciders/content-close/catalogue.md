#### `content.close` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_CONTENT_CLOSE_SECS`; early wake on `lifecycle/`, `planning/`

**Reads:** The store's event head (a declared read); then, in the observe request, the halt stamp and the store's dry run of the beads changed since the carried sequence: lifecycle rows that are terminal while their content bead is open

**Writes or publishes:** A skew check, then one content close per bead

**Library:** `deciders::content_close` (the decision); `worker-host` (the halt stamp, the dry run and each close); the scheduler (the skew check, a store call)

**On failure:** A failed skew check holds the batch. One close per bead, so one failure does not hold back the rest. A close that was held, failed or was lost at a restart is named by the scan of the next moved head. No pass reads the whole store; that sweep is the operator's `spira-lc reconcile-content --apply`.
