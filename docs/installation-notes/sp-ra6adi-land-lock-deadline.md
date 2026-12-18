# sp-ra6adi: the round land waits for the queue lock once, up to a deadline

`queue round land`, run by the batcher, no longer retries ten times with a 30 s sleep between
tries (each try itself waiting `SPIRA_QUEUE_LOCK_WAIT`, so a busy lock could hold a green round
past the throughput watcher's passed grace). It now makes one call, giving `queue` the new key
the new registered key `SPIRA_BATCHER_LAND_LOCK_DEADLINE` (seconds, default 240) as its lock wait. When the lock is
still held, the land effect fails with queue's line naming the holder and the seconds waited, and
the round stays GREEN for the batcher's next turn to ask again.

`SPIRA_BATCHER_LAND_LOCK_ATTEMPTS` and `SPIRA_BATCHER_LAND_LOCK_WAIT` now govern only the
batcher's eject retry. Keep `SPIRA_BATCHER_LAND_LOCK_DEADLINE` below `SPIRA_THROUGHPUT_PASSED_GRACE`.
The key arrives through spira/config-delta.d, applied at activation before the batcher restarts; the fixture pins 200 on purpose, off the default.
