# watch.transitions

How long work waits at each lifecycle state, and whether an edge has stalled. A wake (a store
change, a round, gate, landing-ref or world-state message, or the deadline it armed) asks the
observe for the dwell and what lies outside the store; the answer is decided against the carry,
with the waiting rows' `blocked_by` and the rounds as declared store reads, and the batchers' and
the landing task's carries as declared facts. A table line is logged when what it tables changes;
a stalled edge whose owner is not acting is held as `P0 STALL` on `watch/transitions/<scope>`.
An observe that answers nothing is followed by a read of the activation window, the maintenance
and the observe's phase marker, so a restart or a maintenance is a log line. A store read that
failed is `P0 BLIND` at once. An observe that could not finish is `P0 BLIND` only once no observe has
answered since the first such one for `SPIRA_RECONCILER_GRACE_SECS`; inside the grace it is a log line. It wakes again at the first moment something it is waiting on lapses.
