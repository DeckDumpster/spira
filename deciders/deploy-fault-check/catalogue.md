#### `deploy-fault-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `deploy.faults` fact of `source-disk`: each queue repository's deploy-fault marker, retry stamp, built release, attempt identity, checkout, standing against the release in force, waiting units and live activation, and the retry limits

**Writes or publishes:** A retried build or activation, or a carried marker cleared (`sentinel-pass.deploy`)

**Library:** `deciders` (the decision), `host-checks-wire` (the deploy request); `source-disk` (the read)

**On failure:** A source that did not answer, or a queue it could not list, asks for nothing; the next wake reads again. A retry that did not answer asks for nothing; the next reading decides again.
