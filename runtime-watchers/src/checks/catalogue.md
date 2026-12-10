### Engine checks

The engine runs these for itself. They are no task: they have no mode, appear in no task table and are
reported under `checks` in `scheduler status`, each with its last run, outcome and next due time.

#### `heartbeat`

**Trigger:** Cadence `SPIRA_RUNTIME_HEARTBEAT_SECS`

**Writes or publishes:** An HTTP ping of `SPIRA_RUNTIME_HEARTBEAT_URL`, only when other streams' events advanced

**On failure:** With no URL the ping answers "no heartbeat url configured" and succeeds.

#### `topic-feed`

**Trigger:** `topic.feed` only, from the `topic.changed` source; the release activation record closing; no timer

**Reads:** Whether the runtime is subscribed to the broker

**Writes or publishes:** Condition on `watch/topic-feed/broker` while it is not

**On failure:** While the broker itself is down the publish is held and goes out, then clears, on its return.

#### `wake-audit`

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_SECS`; `wake.sweep_found` from the engine; store prefix `task-reads/`

**Reads:** The engine's reports of runs that found work on the sweep alone, and the store's `task-reads`

**Writes or publishes:** An event on `watch/wake-audit/event`, once per cause per process; the condition `watch/wake-audit/reads`

**On failure:** It has no effect of its own besides the publish.
