#### `session-leftover-check` (CORE)

**Trigger:** No period. A change under `lifecycle/` or a unit's end

**Reads:** The `leftovers.read` fact of `source-disk`: the containers and volumes of the selected backend (podman or rootless Docker) and user units that name a bead, each named bead's latest session, live holder and live gate run or round, and the held alarms, with the backend's name and the observations it cannot provide

**Writes or publishes:** For a container, one runbook attempt a bead (`source-watchers.sop_match`, `sop_result`). Incident `incident:session-leftover-<kind>-<name>` per volume or unit of an ended session, and per container still standing after its attempt, at most twenty new a pass, cleared when the object no longer stands (`sentinel-pass.alarm`)

**Library:** `deciders` (the decision), `sentinel-wire` and `watcher-pure` (the messages); `source-disk` (the read), `source-watchers` (the attempt)

**On failure:** A source that did not answer, or a listing or holder read it could not make, raises and clears nothing; the next wake reads again. An attempt that could not be made is said in the page.
