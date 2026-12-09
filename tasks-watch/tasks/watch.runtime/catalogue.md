#### `watch.runtime` (d)

**Trigger:** 21600 s

**Reads:** Each repository's pinned Rust, Node and Python lines; upstream support tables over HTTP

**Writes or publishes:** Files a bump bead for an unsupported pin, pushes two metrics, appends a "cannot check" line to its log

**Library:** `runtime-watch`, `spira-otel`

**On failure:** A source that cannot be checked is logged, never silent. A pin whose bump is already live is not filed again.
