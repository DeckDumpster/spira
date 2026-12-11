### `sweep.tsd` (c)

**Trigger:** Calendar `SPIRA_RUNTIME_SWEEP_TSD_CALENDAR`; one catch-up pass; a change in `run/tsd`; the moment a family's oldest row is a full day past its retention

**Reads:** Each time-series family's oldest row against its retention

**Writes or publishes:** Prunes one family per request, by rewriting the file under the appenders' lock

**Library:** `deciders` (the decision); `tsd`, run in the `worker-housekeeping` program

**On failure:** A family file replaced while pruning is left for the next pass. A row with an unreadable timestamp is kept.
