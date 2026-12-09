#### `heimdall.watch` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_HEIMDALL_WATCH_SECS`

**Reads:** Scheduler status over the control socket, store conditions, the bead mirror's age in the wiki checkout, one connect to the broker

**Writes or publishes:** Raises, refreshes and clears `heimdall`-owned conditions in the store; retained `alarm/<key>` topics on the broker; a fallback alerts file under `<run>` while the store is unreachable; a `broker-down` condition and one operator mail per broker outage

**Library:** `heimdall`

**On failure:** A condition list that times out means saturated, not unreachable: due raises are held for the next pass. With the store unreachable it still sends alarm topics and carries the raise.
