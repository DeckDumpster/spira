### `main-health` (CORE)

**Trigger:** Its own wake at the reconciler backstop

**Reads:** `reconciler.main-health.read`, run by `source-reconciler`: each fence's verdict on the landing ref

**Writes or publishes:** An incident `reconciler:main-health`

**Library:** `decider`, `reconciler`

**On failure:** A fence that cannot be observed is an unknown reading, handed to an incident once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; a source that is down hands nothing on.
