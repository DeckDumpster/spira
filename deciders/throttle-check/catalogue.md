#### `throttle-check` (CORE)

**Trigger:** No period. A change under `lifecycle/` or to a ref; arms the instant the landing turns stalled

**Reads:** The certified rows and the newest landing from the store, and the `queue.read` fact of `source-disk`: branches, land-ref ancestry, the throttle stamp and the held alarms

**Writes or publishes:** The queue-throttle stamp and its topic (`sentinel-pass.throttle`); incidents `incident:queue-throttle-engaged`, `-stall` and `-lifted` (`sentinel-pass.alarm`), cleared when the state they named ends

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or a store read that failed, raises and changes nothing; the next wake reads again.
