### `dead-holder-reclaim` (CORE)

**Trigger:** A change under `lifecycle/`, the end of a lease or its grace, and its own wake every two minutes

**Reads:** The live lifecycle rows and the `liveness.read` fact of `source-disk`: whether each WORKING row's holder is alive and each holder's session gone

**Writes or publishes:** For a stale row with a dead holder, one `HolderDead` event, a `reclaimed` fact and a note (`store.call`); for one with a live holder, `sentinel-pass.stop_holder`

**Library:** `decider`, `sentinel-rows`, `sentinel-wire`

**On failure:** A source that did not answer, or a holder it could not tell, decides nothing; a write that lost the version race is refused by the store and the next turn reads the row again.
