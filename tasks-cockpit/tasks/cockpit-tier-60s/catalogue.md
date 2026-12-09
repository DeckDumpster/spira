### `cockpit-tier-60s` (g)

**Trigger:** Cadence `SPIRA_RUNTIME_COCKPIT_TIER_60S_SECS`; early wake on store prefixes including `edges/`, `stays/`, `telemetry/sections/`

**Reads:** Six probes: `inflight`, `well`, `repo_labels`, `strands`, `ratelim`, `goodput`

**Writes or publishes:** The same merged snapshot; one `slots` time-series row when a field changed

**Library:** `cockpit-collect`, `cockpit-ops`

**On failure:** As the fast tier. A slots sample that cannot be written is logged and the pass continues.
