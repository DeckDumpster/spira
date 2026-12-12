### `trigger.warden` (f)

**Trigger:** No period. A change under `planning/` or `lifecycle/` and `world/state`; arms a settle after the sweep window turns

**Reads:** The store: open warden sweeps; the world halt

**Writes or publishes:** One warden sweep bead with its lifecycle row

**Library:** `mimir-trigger`; the decision is the `trigger-warden` decider, which decides from the look (`trigger.warden.observe`)

**On failure:** As `trigger.groom`.
