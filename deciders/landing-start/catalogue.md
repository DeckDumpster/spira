### `landing-start` (CORE)

**Trigger:** A change under `lifecycle/`, the end of the landing unit, a change to `world.halted` or `world.draining`, and the next deny-list expiry; at most once a sentinel cadence (two minutes)

**Reads:** The live lifecycle rows, and the `landing.read` fact of `source-disk`: the landing unit's state, the world flags, release skew and the rejudge view

**Writes or publishes:** `sentinel-pass.landing_start` with `SPIRA_LAND_MAXSEC`, `SPIRA_LANDING_LOG_CAP_MB` and `SPIRA_LANDING_LOG_KEEP`

**Library:** `decider`

**On failure:** A source that is down, or a fact it cannot answer, starts nothing; the next wake reads again a cadence later. Rows that cannot be read count as landable work.
