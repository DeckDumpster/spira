#### `session-leftover-check` (CORE)

**Trigger:** No period. A change under `lifecycle/` or a unit's end

**Reads:** The `leftovers.read` fact of `source-disk`: the containers and volumes of the selected backend (podman or rootless Docker) and user units that name a bead, each named bead's latest session, live holder and live gate run or round, and the held alarms, with the backend's name and the observations it cannot provide

**Writes or publishes:** Incident `incident:session-leftover-<kind>-<name>` per object of an ended session, at most twenty new a pass, cleared when the object no longer stands (`sentinel-pass.alarm`)

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or a listing or holder read it could not make, raises and clears nothing; the next wake reads again.
