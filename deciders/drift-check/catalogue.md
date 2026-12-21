#### `drift-check` (CORE)

**Trigger:** A sampler of two minutes

**Reads:** Nothing: it asks `source-disk` for `drift.read`, which reads the unit directory against what the active release ships

**Writes or publishes:** Nothing of its own; the read pushes `spira_unit_drift_files`, which the Grafana rule `spira-unit-drift` judges. It raises no alarm

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A read that did not answer pushes nothing; the next wake reads again.
