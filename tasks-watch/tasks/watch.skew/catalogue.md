#### `watch.skew` (d)

**Trigger:** a change to `SPIRA_RELEASES` or to a land ref; the time a standing refresh decline next alarms

**Reads:** The release in force against the landed base of each repository, through `worker-git`

**Writes or publishes:** An operator question when they differ and no hotfix is recorded; a log line when a refresh keeps being declined; a refresh (fetch, fast-forward, release build and activate) for checkout and release mode, run by `worker-git`

**Library:** the `watch.skew` decider, `skew`

**On failure:** An unsourceable configuration fails the probe as could-not-check. A `queue.local` repository is check-only: the refresh is never asked. A condition already in the carry is not escalated again.
