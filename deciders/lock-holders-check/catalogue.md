#### `lock-holders-check` (CORE)

**Trigger:** A sampler of two minutes while the queue holds work past the stall bound; a change under `batches/`, `deliveries/`, `lifecycle/` or `planning/`, or to a ref; the instant the landing turns stalled

**Reads:** The certified rows, the newest landing and the open rounds from the store, and the `queue.read` fact of `source-disk`: branches, the lock files' holders and the held alarms

**Writes or publishes:** Incident `incident:queue-lock-holders` while the queue is stalled with locks held, cleared when the stall ends (`sentinel-pass.alarm`)

**Library:** `deciders` (the decision), `sentinel-wire` (the messages); `source-disk` (the read)

**On failure:** A source that did not answer, or a store read that failed, raises and clears nothing; the next wake reads again.
