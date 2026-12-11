### `sweep.archive` (b)

**Trigger:** A change to a transcript root or a project directory under it (`SPIRA_TOKEN_PROJECTS` and each persona's `projects`), or a line in `$SPIRA_ARCHIVE/heard.log`, at least `SPIRA_RUNTIME_SWEEP_ARCHIVE_SECS` apart; an index that ended with transcripts left over wakes it at once

**Reads:** Session transcripts under the token-projects directories against their archive cursors

**Writes or publishes:** Stores each changed transcript compressed (a full copy, or appended frames), then appends the index; removes the project directories of retired worktrees once every transcript in them is archived and none was touched in `SPIRA_TOKEN_WINDOW_H`

**Library:** `deciders` (the decision); `sha2`, run in the `worker-housekeeping` program

**On failure:** A missing or mismatching cursor, a shorter source or a rewritten body makes the pass a full copy. An unreadable source is skipped. A failed store goes back to changed and the next store is asked for. Nothing ever deletes a body.
