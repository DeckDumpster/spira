#### `writer-grants` (CORE)

**Trigger:** `serve/spira-lc`, the release's activation lock, `serve/writer-grants`; at most once per `SPIRA_RUNTIME_WRITER_GRANTS_SECS`

**Reads:** The verdict the store server holds on the content writer's grants, and whether an activation is under way, through `worker-host`

**Writes or publishes:** Condition on `watch/writer-grants/all` while a grant is lacking or unreadable

**Library:** none

**On failure:** Unreadable grants are the condition, except while an activation is under way.
