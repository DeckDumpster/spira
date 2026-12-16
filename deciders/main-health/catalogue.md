### `main-health` (CORE)

**Trigger:** Its own wake at the reconciler backstop

**Reads:** `reconciler.main-health.read`, run by `source-reconciler`: each fence's verdict on the landing ref

**Writes or publishes:** An incident `reconciler:main-health`

**Library:** `decider`, `reconciler`

**On failure:** A fence that cannot be observed and a source that is down are unknown readings and hand nothing on; `spira-main-health-unanswered` pages for them.
