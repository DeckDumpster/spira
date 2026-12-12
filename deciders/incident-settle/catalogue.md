#### `incident.settle` (b)

**Trigger:** No period. A change under `lifecycle/`, `planning/`, `incidents/`, `readiness/` or `deliveries/`, the release directory or a unit's end; a wake a cadence later only while a pass left work it had no room for

**Reads:** Declared facts: the open incidents and the lifecycle rows of their fixes. In the observe request: whether the fix each waits on has landed and is in the active release, and the detector's reading

**Writes or publishes:** Closes the incident with evidence, or writes a note then a label, and appends the incident log

**Library:** `deciders::incident_settle` (the decision, with `incident-pure`'s `settle_one`); `worker-host` (the observe and the log); the writes are store calls

**On failure:** The label follows only a successful note, so a failed note is retried whole. A close or note lost at a restart returns the incident to open; the note may then be written twice.
