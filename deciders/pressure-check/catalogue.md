#### `pressure-check` (CORE)

**Trigger:** Cadence of the sentinel pass it ran in (two minutes)

**Reads:** The `pressure.read` fact of `source-disk`: the temp directory's room and what its tmpfs holds, memory total, io and memory PSI, and the write counters of the host and each unit cgroup

**Writes or publishes:** Conditions `incident:pressure-tmp-held`, `incident:pressure-tmp-free`, `incident:pressure-psi-io` and `incident:pressure-psi-memory` while they stand, cleared when they do not (`sentinel-pass.condition`); each pass, the pressure band and the host section published (`sentinel-pass.host_section`)

**Library:** `deciders` (the decision), `host-checks-wire` (the conditions); `source-disk` (the read)

**On failure:** A source that did not answer, or a reading with nothing readable, raises and clears nothing; the next wake reads again.
