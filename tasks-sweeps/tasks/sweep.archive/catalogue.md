### `sweep.archive` (c)

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_ARCHIVE_SECS`

**Reads:** Session transcripts under the token-projects directory against their archive cursors

**Writes or publishes:** Stores each changed transcript compressed (a full copy, or appended frames), then appends the index

**Library:** none (in module, `sha2`)

**On failure:** A missing or mismatching cursor, a shorter source or a rewritten body makes the pass a full copy. An unreadable source is skipped. Nothing ever deletes a body.
