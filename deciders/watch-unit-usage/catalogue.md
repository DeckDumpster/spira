#### `watch.unit_usage` (e)

**Trigger:** Period 60 s: cgroup counters no event reports

**Reads:** The control-group counters of every unit of the harness user, per unit class, through `worker-host`

**Writes or publishes:** Pushes the sample to the metrics store

**Library:** `deciders` (the wake); `worker-host` (the read and the push); `spira-otel`, `runtime`

**On failure:** As `watch.dwarf_usage`.
