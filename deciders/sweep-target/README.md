# sweep.target

Removes idle build output. A wake asks `worker-housekeeping` to observe: free space under the
worktree root; the foreign-cache run directories stale and unreferenced; the hand-built cargo
targets nothing has written for `SPIRA_HAND_TARGET_IDLE_SECS`; and, only below the floor, each
worktree's output with its idle age, whether its holder is alive and its size. From that
snapshot it asks to remove each stale foreign run that is not busy, each hand-built target (keyed
by its path and when it was written, so a rebuild is a new removal) and, when free space is
below `SPIRA_REAP_DISK_FLOOR_GIB`, the idle, not busy output oldest first until the deficit is
covered (the last one taken may overshoot). Free space it could not read reclaims nothing. The
program re-checks each removal when it runs it.

It carries nothing and wakes again when the soonest thing not yet stale becomes so. A failed or
timed-out request changes nothing.
