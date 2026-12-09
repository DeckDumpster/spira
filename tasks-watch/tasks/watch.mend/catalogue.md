### `watch.mend` (d)

**Trigger:** 120 s; early wake on `mendings/`, `history/`

**Reads:** Mendings past their deadline, beads mended more than twice in a day, scoped stops whose bead condition is met

**Writes or publishes:** Appends alarm lines to the mend-watch log; lifts a scoped stop whose condition is met

**Library:** `spira-store`

**On failure:** A breach already in the carry is not written again. A stop with a free-text or unparsable condition is kept, with the reason logged.
