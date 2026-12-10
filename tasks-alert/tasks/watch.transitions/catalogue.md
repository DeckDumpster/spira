#### `watch.transitions` (e)

**Trigger:** Cadence `SPIRA_TRANSITIONS_PERIOD`; `gate/#` jobs; `round/#`, whose `progress` is the delivery owner's heartbeat

**Reads:** Dwell per lifecycle state from the store, release activation records, owner heartbeats, pull request reads for `pr` repositories, through `worker-git`

**Writes or publishes:** One line in the transitions log when the table changed; `P0 STALL` and `P0 BLIND` conditions on `watch/transitions/<repo>` and `/all`

**Library:** `release`, `spira-world`, `landing-pass`

**On failure:** A failed or timed-out observe is BLIND, never an all-clear. Inside an activation's store-restart window an unreadable store is a log line only. A pass that cannot read keeps what it held.
