### `intake.gh_closeout` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_GH_CLOSEOUT_SECS`; early wake on `gh-closeout/`

**Reads:** Count of pending closeout rows in the store

**Writes or publishes:** Comments on, and closes, the issue of each bead recorded as landed, superseded or dropped; removes the row

**Library:** `gh-intake`

**On failure:** A failed forge call leaves the row for the next tick. None pending, or a halted world, ends the tick.
