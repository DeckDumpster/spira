### `sweep.reclaim` (b)

**Trigger:** A change in the compile cache directory, the temporary root, a repository's object directory (the wiki checkout's included) or the run directory (where the unit logs are), at least `SPIRA_RUNTIME_SWEEP_RECLAIM_SECS` apart; the time the soonest too-fresh temporary directory has idled long enough; a failed maintenance a lock-age later

**Reads:** The compile cache size, idle top-level temporary directories, the loose-object backlog of each repository and of the wiki checkout (`SPIRA_WIKI`, when set), log sizes

**Writes or publishes:** Trims the cache to its cap, removes idle temporary directories, runs git maintenance (loose objects and incremental repack), caps logs by copying the newest lines aside and truncating in place

**Library:** `deciders` (the decision); `reclaim`, run in the `worker-housekeeping` program

**On failure:** A maintenance lock younger than 1200 s is an error for that repository and never stops the others; an older one is removed. Lines a log cap drops are not recoverable; everything else is rebuildable.
