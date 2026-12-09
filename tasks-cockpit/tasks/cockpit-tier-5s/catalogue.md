### `cockpit-tier-5s` (g)

**Trigger:** Cadence `SPIRA_RUNTIME_COCKPIT_TIER_5S_SECS`; early wake on `lifecycle/`, `readiness/`, `batches/`, `planning/`, `conditions/`, `asks/`, `mendings/`, `landed/`

**Reads:** Probes `now`, `slots` and the fast view group, in process, each under its own timeout

**Writes or publishes:** The merged key-value snapshot, retained on `cockpit/snapshot`; every pass also keeps the ops document current

**Library:** `cockpit-collect`, `cockpit-ops`

**On failure:** Only the instance named by `SPIRA_RUNTIME_COCKPIT_TIER_WRITE` may write; any other refuses. A probe that fails or times out is answered `stale` with its last good values when it has answered before in this process; when it never has, it is answered `error` or `timeout` with no values. A failed read is never 0. A failed publish drops the carried digest so the next pass publishes again.
