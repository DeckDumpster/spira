# A round opened by hand is driven, or not opened

`queue round open` now refuses, changing nothing, while the world is stopped (outside cutover mode),
the repository's rounds are stopped, or its cuts are held.

`spira-lc requeue-orphans` with no `--stale-secs` takes apart a round that never began only once it is
older than `SPIRA_BATCHER_ORPHAN_REDRIVE_SECS` plus 120 seconds (it was 120 seconds flat), and refuses
when that key cannot be read.

`batcher.local` files each request in flight under its request key. The entries an earlier release
filed are dropped at its next turn; nothing needs to be cleared by hand.
