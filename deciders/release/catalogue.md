### `release` (CORE)

**Trigger:** Its own wake at the reconciler backstop

**Reads:** `source-host.release.read`: the resolved home, the resolved current release, and whether the home is on `main`

**Writes or publishes:** an incident `reconciler:release` for a gap standing past the grace

**Library:** `decider`

**On failure:** A reading `source-host` did not answer is handed to an incident `reconciler:release` once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; the next wake reads again.
