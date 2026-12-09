#### `brain-dirty` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_BRAIN_DIRTY_SECS`

**Reads:** Uncommitted paths in the wiki checkout with their modification times, the `wiki.dirty` fact of `source-disk`, the program the scheduler hosts over a local socket (its facts are declared in `sources/source-disk.json`)

**Writes or publishes:** Condition on `watch/brain-dirty/all` while a path is older than `SPIRA_BRAIN_DIRTY_AGE`

**Library:** `decide-brain-dirty` (the decision); `source-disk` (the read)

**On failure:** A program that exited or did not answer in 5 s fails that message by name; the condition is left as it was, the program is started again before the next message, and a message open at a restart reaches the row as "lost at restart".
