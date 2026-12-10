#### `watch.dwarf_usage` (e)

**Trigger:** Period `SPIRA_RUNTIME_DWARF_USAGE_SECS`: cgroup counters no event reports

**Reads:** Each live dwarf unit's control-group counters and the size of its worktree and build directory, through `worker-host`

**Writes or publishes:** Pushes the sample to the metrics store

**Library:** `deciders` (the wake); `worker-host` (the read and the push); `spira-otel`

**On failure:** Measurement only. A refused push or a missing endpoint fails the probe and nothing else.
