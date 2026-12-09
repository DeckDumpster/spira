### `sweep.reclaim` (c)

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_RECLAIM_SECS`

**Reads:** The compile cache size, idle top-level temporary directories, the loose-object backlog of each repository and of the wiki checkout (`SPIRA_WIKI`, when set), log sizes

**Writes or publishes:** Trims the cache to its cap, removes idle temporary directories, runs git maintenance (loose objects and incremental repack), caps logs by copying the newest lines aside and truncating in place

**Library:** `reclaim`

**On failure:** A maintenance lock younger than 1200 s is an error for that repository and never stops the others; an older one is removed. Lines a log cap drops are not recoverable; everything else is rebuildable.
