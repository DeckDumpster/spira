### `lc.ship` (c)

**Trigger:** Cadence `SPIRA_LC_SHIP_SECS`

**Reads:** Counts of staged revlog runs, snapshots and snapshot sums in the control store's ship queue

**Writes or publishes:** Uploads each kind oldest first to `SPIRA_LC_BACKUP_URL`; writes `last-drain.json` after every pass

**Library:** `state-store-sqlite`

**On failure:** A drain stops at the first refusal so the retry is the same object. Any outcome returns the kind to idle and a request past its deadline counts as idle, so a lost outcome cannot wedge it. With no destination nothing is asked.
