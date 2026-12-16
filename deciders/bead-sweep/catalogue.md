#### `bead-sweep` (CORE)

**Trigger:** No period. Wakes on `lifecycle/`, `readiness/`, `planning/` and a new scoped stop; arms the next threshold crossed by time alone, and a retry of a pass whose facts could not be read

**Reads:** The live content beads (their bd status judged by the decider through the non-work scope, `nonwork-pure`), the live lifecycle rows, and the rows of the beads named without a live row, as the decider's declared reads; the open asks; the sentinel call's carry; scoped stops, integrations, the repo map and the Concierge's mail about ask-held beads through its observe

**Writes or publishes:** Repairs an open bead that has no lifecycle row; conditions on `watch/bead-sweep/<id>`

**Library:** `deciders::bead_sweep` (the decider)

**On failure:** A failed read, observe or repair decides nothing; a pass that could not read its facts is retried on the shared schedule, and otherwise the next wake reads again.
