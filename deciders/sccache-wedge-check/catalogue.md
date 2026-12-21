#### `sccache-wedge-check` (CORE)

**Trigger:** A sampler of two minutes

**Reads:** The `cgroup.build-cpu` fact of `source-disk`: each live build unit's cgroup CPU counter and process count, the bound, the bound and the server's unit

**Writes or publishes:** The sccache health note in the gate-death ledger every reading (`sentinel-pass.sccache_note`); a restart of the cache server's unit when a build unit is flat past the bound (`sentinel-pass.unit_restart`)

**Library:** `deciders` (the decision), `host-checks-wire` and `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or a unit manager it could not list, notes and restarts nothing and keeps what it saw; the next wake reads again.
