#### `sccache-wedge-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `cgroup.build-cpu` fact of `source-disk`: each live build unit's cgroup CPU counter and process count, the bound, the server's unit and the held alarms

**Writes or publishes:** The sccache health note in the gate-death ledger every reading (`sentinel-act.sccache_note`); a restart of the cache server's unit when a build unit is flat past the bound (`sentinel-act.unit_restart`), then incident `incident:sccache-wedge`, cleared when no unit is flat (`sentinel-act.alarm`)

**Library:** `deciders` (the decision), `host-checks-wire` and `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or a unit manager it could not list, notes, restarts, raises and clears nothing and keeps what it saw; the next wake reads again.
