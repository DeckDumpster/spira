#### `watch.throughput` (e)

**Trigger:** 60 s; early wake on `lifecycle/`, `batches/`, and a batcher's `batcher.local.land_refused`

**Reads:** Per repository: unheld beads waiting to land and since when, the last landing on the landing ref, round records, reservations and scoped stops, each open round's row and recorded progress, the live mending rows, the batcher's certify leg, the host-slot wait and (for a repo about to page) a forge batch's CI activity, run state and time limit, through `worker-git`

**Writes or publishes:** One express P0 incident raised per stall episode, its unheld item closed when the episode ends; removes round record files for rounds the store has ended (in `worker-git`); conditions on `watch/throughput/<repo>` and `/all` (a green round unlanded past the grace, or at once with the refusal's line when the batcher's carry records its land refused); a dependency wait as an event on `/event`

**Library:** `decider` (the `watch-throughput` decider, which takes the batchers' carries as declared facts); the observe and the clear are `worker-git`'s, the filing and the close `worker-surfaces`'s

**On failure:** A count that cannot be read files nothing and is held as BLIND once it has lasted the stall bound. A store read that fails inside an activation's restart window says nothing. A record file naming a round the store holds open is refused clearing and held by name.
