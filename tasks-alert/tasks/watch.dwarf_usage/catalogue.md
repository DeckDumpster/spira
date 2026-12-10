### `watch.dwarf_usage` (e)

**Trigger:** Cadence `SPIRA_RUNTIME_DWARF_USAGE_SECS`

**Reads:** Each live dwarf unit's control-group counters and the size of its worktree and build directory, through `worker-host`

**Writes or publishes:** Pushes the sample to the metrics store

**Library:** `spira-otel`

**On failure:** Measurement only. A refused push or a missing endpoint fails the probe and nothing else.
