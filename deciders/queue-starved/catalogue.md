### `queue-starved` (CORE)

**Trigger:** A change under `lifecycle/` or `planning/`, and its own wake every two minutes

**Reads:** The live lifecycle rows, the open content rows, and the `stack-conflicts.read` fact of `source-disk`: each prerequisite's marker tip and age

**Writes or publishes:** `sentinel-pass.incident_event` with a `queue.starved` event for each standing finding, once

**Library:** `decider`

**On failure:** Anything that could not be read decides nothing and leaves the findings carried; a failed event is forgotten so the next turn asks again.
