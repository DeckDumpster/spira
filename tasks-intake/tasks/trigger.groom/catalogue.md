### `trigger.groom` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_TRIGGER_GROOM_SECS`; `persona/groom/pass`

**Reads:** The store: open trigger beads and the graph-hygiene score; the world halt; when the last finished pass ended, from the topic and carried

**Writes or publishes:** One groomer bead with its lifecycle row

**Library:** `groomer`, `mimir-trigger`; the decision is the `trigger-groom` decider, which decides from the look (`trigger.groom.observe`) and carries the last finished pass

**On failure:** Carries only the last finished pass. Files only when no trigger is open, the lane is admitted, and the score (READY, WORKING and REWORK rows plus landings since the last groom pass) reaches `SPIRA_GROOM_THRESHOLD`. The effect re-counts open triggers and refuses when one exists. A failed count is a skip; the next tick retries.
