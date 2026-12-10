#### `watch.store_unit` (e)

**Trigger:** When the unit's state is delivered; no interval

**Reads:** The bead store unit's state from the unit manager, through `worker-host`

**Writes or publishes:** One operator alert when the unit is neither active nor activating and one clear when it is back (signal plane); condition on `watch/store-unit/all`

**Library:** `mail`

**On failure:** With `SPIRA_DOLT_DATA` empty no unit is installed and nothing is sent.
