### `landing-stale` (CORE)

**Trigger:** A change under `lifecycle/`, the end of the landing unit and the moment the landing turns stale; at most once a sentinel cadence (two minutes)

**Reads:** The live lifecycle rows, and the `landing.read` fact of `source-disk`: the landing unit's state and the age since it last ended, the rejudge view and the `landing.log` tail

**Writes or publishes:** `sentinel-pass.ask` of "Spira is landing nothing", once per stall

**Library:** `decider`

**On failure:** A source that is down, or a fact it cannot answer, asks nothing; the next wake reads again a cadence later.
