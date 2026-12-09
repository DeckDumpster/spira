#### `watch.refusals` (d)

**Trigger:** 3600 s

**Reads:** Refused lifecycle events over a trailing window, grouped into classes

**Writes or publishes:** Files one incident per class past its baseline, at most once per repeat window

**Library:** `refusal-watch`, `incident`

**On failure:** A failed filing is heard and the class is deferred to the next tick.
