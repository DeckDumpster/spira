#### `watch.transitions` (e)

**Trigger:** Cadence `SPIRA_TRANSITIONS_PERIOD`; `gate/#` jobs; `round/#`, whose `progress` is the delivery owner's heartbeat

**Reads:** Dwell per lifecycle state from the store, release activation records, owner heartbeats, the gate queue and landed ancestry, through `worker-git`; the waiting rows' `blocked_by` and the rounds as declared store reads; the batchers' refusals and the landing task's pull request reads as their carries

**Writes or publishes:** One line in the transitions log when the table changed; `P0 STALL` and `P0 BLIND` conditions on `watch/transitions/<repo>` and `/all`

**Library:** `decider` (the `watch-transitions` decider); the observe, the read of what stood when it answered nothing and the log append are `worker-git`'s

**On failure:** A failed or timed-out observe is never an all-clear: a store read that failed is BLIND at once, and an observe that could not finish is BLIND once none has answered for `SPIRA_RECONCILER_GRACE_SECS` since the first, a log line until then. Inside an activation's store-restart window an unreadable store is a log line only. A pass that cannot read keeps what it held.
