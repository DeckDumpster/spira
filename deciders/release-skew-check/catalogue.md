#### `release-skew-check` (CORE)

**Trigger:** No period. A change to the release directories or a unit's end; arms the instant a reading next changes by time alone

**Reads:** The `units.releases` fact of `source-disk`: the release each active `spira-*` unit runs, when `current` was last repointed, the two limits and the held alarms

**Writes or publishes:** Incident `incident:release-skew` while live units span more than one release past the bound, cleared when one release is live (`sentinel-pass.alarm`)

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or a unit manager it could not list, raises and clears nothing and keeps `since`; the next wake reads again.
