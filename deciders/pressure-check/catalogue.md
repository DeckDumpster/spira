#### `pressure-check` (CORE)

**Trigger:** A sampler of two minutes

**Reads:** Nothing

**Writes or publishes:** Each pass, the pressure band and the host section published (`sentinel-pass.host_section`)

**Library:** `deciders` (the decision), `host-checks-wire` (the request)

**On failure:** The next wake publishes again.
