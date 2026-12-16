### `steward-upkeep`

**Trigger:** Store change under `lifecycle/` only: the `LANDED` transition of an item in a repository with a brief

**Reads:** The states of the ids that moved; for each landed item its repository, the landing ref's head, the brief, the trees before and after, the departures and rulings the brief holds, and the amendments still open

**Writes or publishes:** A Surfaces correction committed and landed on a carrier item (`steward surfaces`); an amendment ask for each fault of the brief that carries proposed text and is not open (`steward-upkeep.act`); one steward session for what is left to judge; the cover of the surfaces open amendments name; the open-amendment, age and broken-pointer gauges

**Library:** `deciders::steward_upkeep` (the decider); `git` and `steward`'s machinery for the observe, which `worker-git` runs

**On failure:** Upkeep holds nothing: an observe that did not answer is read again at the next wake, and the item stays `LANDED`.
