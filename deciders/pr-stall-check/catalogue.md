#### `pr-stall-check` (CORE)

**Trigger:** No period. A change under `lifecycle/`; arms the instant a PR next turns old

**Reads:** The certified rows from the store, and the `repo.branches` fact of `source-disk`: the repository holding each old row's branch, its landing mode and the held alarms

**Writes or publishes:** Incident `incident:pr-stall-unopened:<repo>:<id>` while the bead has no pull request, cleared when it has (`sentinel-pass.alarm`)

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or a store read that failed, raises and clears nothing; the next wake reads again.
