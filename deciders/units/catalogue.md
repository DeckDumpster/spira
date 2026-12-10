### `units` (CORE)

**Trigger:** Its own wake at the reconciler backstop

**Reads:** `source-host.units.read`: each enabled unit's systemd state, its suspension, and the running activation

**Writes or publishes:** `host.unit.start` or `host.unit.enable`, run by `source-host`; an incident `reconciler:units` for a gap its steps do not close

**Library:** `decider`

**On failure:** A reading `source-host` did not answer is handed to an incident `reconciler:units` once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; the next wake reads again.
