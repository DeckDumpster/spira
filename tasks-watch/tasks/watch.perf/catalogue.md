#### `watch.perf` (d)

**Trigger:** 300 s

**Reads:** Latency of the store probes listed in the perf-probe file, with phases and top callers

**Writes or publishes:** Appends alarm lines to the perf-watch log and slow samples to the slow log, pushes a metric per probe, holds each alarm on `watch/perf-watch/<probe>`

**Library:** `perf-watch`, `spira-otel`

**On failure:** A timed-out probe is itself an alarm. A lost metric push is a gap in the series, not a failure. A malformed probe file refuses at boot.
