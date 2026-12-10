#### `writer-grants` (CORE)

**Trigger:** `serve/spira-lc`, the release's activation lock, `serve/writer-grants`; at most once per `SPIRA_RUNTIME_WRITER_GRANTS_SECS`

**Reads:** The verdict the store server holds on the content writer's grants, a fact the scheduler fetches before the turn; whether an activation is under way, through `worker-host`

**Writes or publishes:** Condition on `watch/writer-grants/all` while a grant is lacking or unreadable

**Library:** `deciders::writer_grants` (the decider); `release` for the waiting record

**On failure:** Unreadable grants are the condition, except while an activation is under way.
