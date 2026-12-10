#### `incident.probe` (e)

**Trigger:** 3600 s; whole row on the signal plane

**Reads:** The newest probe attempt under `<run>`, through `worker-host`

**Writes or publishes:** One probe mail through the primary delivery path to the `alarms-probe` mailbox

**Library:** `incident`, `mail`

**On failure:** It refuses the fallback path by design, so a broken primary shows as a failed probe.
