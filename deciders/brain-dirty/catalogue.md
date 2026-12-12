#### `brain-dirty` (CORE)

**Trigger:** No period. Wakes on a change to what it watches; arms the instant a dirty file next crosses its age

**Reads:** Uncommitted paths in the wiki checkout with their modification times, the `wiki.dirty` fact of `source-disk`, the program the scheduler hosts over a local socket (its facts are declared in `source-disk/program.json`)

**Writes or publishes:** Condition on `watch/brain-dirty/all` while a path is older than `SPIRA_BRAIN_DIRTY_AGE`

**Library:** `deciders` (the decision); `source-disk` (the read)

**On failure:** A program that exited or did not answer in 5 s fails that message by name; the condition is left as it was, the program is started again before the next message, and a message open at a restart reaches the row as "lost at restart".
