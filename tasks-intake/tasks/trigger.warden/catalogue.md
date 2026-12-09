### `trigger.warden` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_TRIGGER_WARDEN_SECS`

**Reads:** The store: open warden sweeps; the world halt

**Writes or publishes:** One warden sweep bead with its lifecycle row

**Library:** `mimir-trigger`

**On failure:** As `trigger.groom`.
