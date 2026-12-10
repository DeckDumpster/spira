### `margin-comments` (CORE)

**Trigger:** `margin.changed` and `margin.unreachable` from the source, heard by its decider; its own wake three minutes into an unanswered run, and a sweep `SPIRA_RUNTIME_SWEEP_SECS` after a sweep or a failed act

**Reads:** The review reader's change feed

**Writes or publishes:** Publishes each operator comment on the retained topic `review/<id>`; on a publish, runs the review unseal or says a design page published on `review/<id>`; condition on `watch/margin-comments/all` while an overdue feed is unreachable; an event on `/event` for a dropped act

**Library:** `deciders::margin_comments` (the decider); `margin-client` for the runners

**On failure:** The next sweep asks a failed act again, up to its attempts.
