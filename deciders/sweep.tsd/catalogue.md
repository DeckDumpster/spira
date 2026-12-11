### `sweep.tsd` (c)

**Trigger:** A change under `run/tsd` and the age deadline of the next family to expire; never closer than `SPIRA_RUNTIME_SWEEP_TSD_SECS`

**Reads:** Each time-series family's oldest row against its retention

**Writes or publishes:** Prunes one family per request, by rewriting the file under the appenders' lock

**Library:** `deciders` (the decision); `tsd`, run in the `worker-housekeeping` program

**On failure:** A family file replaced while pruning is left for the next pass. A row with an unreadable timestamp is kept.
