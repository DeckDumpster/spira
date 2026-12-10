### `watch.unit_usage` (e)

**Trigger:** 60 s

**Reads:** The control-group counters of every unit of the harness user, per unit class, through `worker-host`

**Writes or publishes:** Pushes the sample to the metrics store

**Library:** `spira-otel`, `runtime`

**On failure:** As `watch.dwarf_usage`.
