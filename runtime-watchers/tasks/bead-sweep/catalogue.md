#### `bead-sweep` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_BEAD_SWEEP_SECS`; early wake on `lifecycle/`, `readiness/`, `planning/`

**Reads:** One snapshot classifying every live bead as OK, BLOCKED, HELD, ASK or SUSPECT

**Writes or publishes:** Repairs an open bead that has no lifecycle row; conditions on `watch/bead-sweep/<id>`

**Library:** `sentinel`, `bead`

**On failure:** Failures are not heard, except a timeout; the next tick reads again.
