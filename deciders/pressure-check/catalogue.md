#### `pressure-check` (CORE)

**Trigger:** A sampler of two minutes

**Reads:** `source-disk.series.push`, which pushes the series the alert rules read

**Writes or publishes:** Each pass, the pressure band and the host section published (`sentinel-pass.host_section`)

**Library:** `deciders` (the decision), `host-checks-wire` (the request)

**On failure:** The next wake publishes again.
