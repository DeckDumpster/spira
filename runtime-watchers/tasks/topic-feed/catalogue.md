### `topic-feed`

**Trigger:** `topic.feed` only, from the `topic.changed` source; no timer

**Reads:** Whether the runtime is subscribed to the broker

**Writes or publishes:** Condition on `watch/topic-feed/broker` while it is not

**Library:** none (in-process)

**On failure:** While the broker itself is down the publish is held and goes out, then clears, on its return.
