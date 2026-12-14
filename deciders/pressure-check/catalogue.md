#### `pressure-check` (CORE)

**Trigger:** A sampler of two minutes

**Reads:** The `pressure.read` fact of `source-disk`: the temp directory's room and what its tmpfs holds, memory total

**Writes or publishes:** Conditions `incident:pressure-tmp-held` and `incident:pressure-tmp-free` while they stand, cleared when they do not (`sentinel-pass.condition`); each pass, the pressure band and the host section published (`sentinel-pass.host_section`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the read)

**On failure:** A source that did not answer, or an unreadable temp directory, raises and clears nothing; the next wake reads again.
