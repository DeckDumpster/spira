### `incident.file` (f)

**Trigger:** Store change under `incidents/` only (no polling); a retry time it reports with `Due`; the store views' first load

**Reads:** Unfiled incident rows, delivered as the fact `incidents list`; through `worker-host`, the repository map for the lanes a refused row's repository admits

**Writes or publishes:** Files up to `SPIRA_INCIDENT_DRAIN_BATCH` incidents as beads per pass

**Library:** `deciders`; `incident` in `worker-host`, which runs the pass (`incident.file.run`) and the lanes look (`incident.file.observe`, asked only while a row stands refused)

**On failure:** A look or a pass the store did not answer is tried again at the next wake. A halt holds the run until resume.
