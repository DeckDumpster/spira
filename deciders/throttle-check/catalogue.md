#### `throttle-check` (CORE)

**Trigger:** No period. A change under `lifecycle/` or to a ref

**Reads:** The certified rows and the newest landing from the store, and the `queue.read` fact of `source-disk`: branches, land-ref ancestry and the throttle stamp

**Writes or publishes:** The queue-throttle stamp and its topic (`sentinel-pass.throttle`). It raises no alarm

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or a store read that failed, changes nothing; the next wake reads again.
