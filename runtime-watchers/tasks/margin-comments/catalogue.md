### `margin-comments` (CORE)

**Trigger:** `margin.changed` and `margin.unreachable` from the source; an overdue timer; a `Due` `SPIRA_RUNTIME_SWEEP_SECS` after a failed act

**Reads:** The review reader's change feed

**Writes or publishes:** Publishes each operator comment on the retained topic `review/<id>`; on a publish, runs the review unseal or says a design page published on `review/<id>`; condition on `watch/margin-comments/all` while an overdue feed is unreachable; an event on `/event` for a dropped act

**Library:** `margin-client`

**On failure:** That `Due` sweeps failed acts for another try.
