### `sweep.tsd` (c)

**Trigger:** Calendar `SPIRA_RUNTIME_SWEEP_TSD_CALENDAR`; one catch-up pass

**Reads:** Each time-series family's oldest row against its retention

**Writes or publishes:** Prunes one family per effect, by rewriting the file under the appenders' lock

**Library:** `tsd`

**On failure:** A family file replaced while pruning is left for the next pass. A row with an unreadable timestamp is kept.
