### `incident.file` (f)

**Trigger:** Store change under `incidents/` only (no polling); a retry time it reports with `Due`; the store views' first load

**Reads:** Unfiled incident rows from the in-process store view

**Writes or publishes:** Files up to `SPIRA_INCIDENT_DRAIN_BATCH` incidents as beads per pass

**Library:** `incident`

**On failure:** A look or a pass the store did not answer is tried again after one minute. A halt holds the run until resume.
