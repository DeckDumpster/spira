#### `asks` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_SECS`; early wake on `planning/`, `lifecycle/`

**Reads:** Open asks, and for each a fact that already settles it (its work bead is over, or a design it names is approved)

**Writes or publishes:** Condition on `watch/asks/<ask>-<hash>`; closes nothing

**Library:** none

**On failure:** Reports only. Pairs past the store row's bound are counted, not named.
