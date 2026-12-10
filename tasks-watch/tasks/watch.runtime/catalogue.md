#### `watch.runtime` (d)

**Trigger:** a change under `lifecycle/` or to a land ref; the start of the day a pinned release line ends; a 21600 s poll, the upstream tables not pushing

**Reads:** Each repository's pinned Rust, Node and Python lines; upstream support tables over HTTP

**Writes or publishes:** Files a bump bead for an unsupported pin, pushes two metrics, appends a "cannot check" line to its log

**Library:** the `watch.runtime` decider, `spira-otel`

**On failure:** A source that cannot be checked is logged, never silent. A pin whose bump is already live is not filed again.
