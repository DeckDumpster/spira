### `hel.reap_terminal` (c)

**Trigger:** Changes to its watched rows and worktree root, and the age deadline of its oldest unheld entry; never closer than `SPIRA_RUNTIME_HEL_REAP_TERMINAL_SECS`

**Reads:** Worktrees and scratch entries of beads whose row is terminal

**Writes or publishes:** Destroys the worktree, removes scratch, prunes once per repository that lost one

**Library:** `hel`

**On failure:** Refuses a path outside the worktree root, a live holder or a working row. A symlink is unlinked, never followed. A halted world or a refused list leaves only the probe.
