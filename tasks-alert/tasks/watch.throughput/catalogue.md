#### `watch.throughput` (e)

**Trigger:** 60 s; early wake on `lifecycle/`, `batches/`

**Reads:** Per repository: unheld beads waiting to land and since when, the last landing on the landing ref, round records, abandoned rounds, passing-versus-landed ratio, through `worker-git`

**Writes or publishes:** One express P0 incident per stall episode; removes round record files for rounds the store has ended (in `worker-git`); conditions on `watch/throughput/<repo>` and `/all`; a dependency wait as an event on `/event`

**Library:** `decider` (the `watch-throughput` decider, which takes the batchers' carries as declared facts); the observe, the filing, the close and the clear are `tasks-alert`'s runners, on `incident` and `spira-world`

**On failure:** A count that cannot be read files nothing and is held as BLIND once it has lasted the stall bound. A store read that fails inside an activation's restart window says nothing. A record file naming a round the store holds open is refused clearing and held by name.
