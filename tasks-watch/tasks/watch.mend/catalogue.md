### `watch.mend` (d)

**Trigger:** a change under `mendings/`, `mends/`, `history/`; a `stop/` message; the next mending deadline or mend age-out

**Reads:** Mendings past their deadline, beads mended more than twice in a day, scoped stops whose bead condition is met

**Writes or publishes:** Appends alarm lines to the mend-watch log; lifts a scoped stop whose condition is met

**Library:** the `watch.mend` decider, `spira-config`

**On failure:** A breach already in the carry is not written again. A stop with a free-text or unparsable condition is kept, with the reason logged.
