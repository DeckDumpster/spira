#### `deploy-fault-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `deploy.faults` fact of `source-disk`: each queue repository's deploy-fault marker, retry stamp, built release, attempt identity, checkout, standing against the release in force, waiting units and live activation, the retry limits and the held alarms

**Writes or publishes:** Incident `incident:deploy-fault:<repo>:<head>` while a fault stands, cleared when it ends (`sentinel-pass.alarm`); a retried build or activation, or a carried marker cleared (`sentinel-pass.deploy`)

**Library:** `deciders` (the decision), `sentinel-wire` (the alarms), `host-checks-wire` (the deploy request); `source-disk` (the read)

**On failure:** A source that did not answer, or a queue it could not list, raises and clears nothing; the next wake reads again. A retry that did not answer raises nothing; the next reading alarms.
