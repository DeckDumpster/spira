### `intake.gh_closeout` (f)

**Trigger:** No period. A change under `gh-closeout/` and `world/state`

**Reads:** The pending closeout rows in the store, as a declared fact; whether the world is halted, from the halt file

**Writes or publishes:** Comments on, and closes, the issue of each bead recorded as landed, superseded or dropped; removes the row

**Library:** `deciders`; `gh-intake` in `worker-github`, which runs the drain and the halt look

**On failure:** A failed forge call leaves the row for the next wake. None pending, or a halted world, ends the turn.
