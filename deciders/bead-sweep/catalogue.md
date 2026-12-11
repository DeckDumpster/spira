#### `bead-sweep` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_BEAD_SWEEP_SECS`; early wake on `lifecycle/`, `readiness/`, `planning/`; its decider's wake at the next threshold crossed by time alone

**Reads:** The live content beads (their bd status judged by the decider through the non-work scope, `nonwork-pure`), the live lifecycle rows, and the rows of the beads named without a live row, as the decider's declared reads; the sentinel call's carry; scoped stops, integrations and the repo map through its observe

**Writes or publishes:** Repairs an open bead that has no lifecycle row; conditions on `watch/bead-sweep/<id>`

**Library:** `deciders::bead_sweep` (the decider)

**On failure:** A failed read, observe or repair decides nothing; the next wake reads again.
