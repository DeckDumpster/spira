### `broker.exec` (d)

**Trigger:** Store change under `work-requests/` or `work-request-index/` only; the time a running request goes stale

**Reads:** Queued and running work requests

**Writes or publishes:** Takes a request, runs `spira-lc work-exec <id>` in `worker-host` under a time bound, and finishes the request

**Library:** `spira-store`

**On failure:** A runner that dies, is cut off at its bound or is lost to a restart leaves the request finished with exit 124 and the stage it reached. A request that is not queued is refused by the store, so it never runs twice. In observe mode requests stay queued.
