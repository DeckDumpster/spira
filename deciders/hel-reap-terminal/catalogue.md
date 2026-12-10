### `hel.reap_terminal` (c)

**Trigger:** Calendar `SPIRA_RUNTIME_HEL_REAP_TERMINAL_CALENDAR` with jitter; one catch-up pass

**Reads:** Worktrees and scratch entries of beads whose row is terminal

**Writes or publishes:** Destroys the worktree, removes scratch, prunes once per repository that lost one

**Library:** `hel`

**On failure:** Refuses a path outside the worktree root, a live holder or a working row. A symlink is unlinked, never followed. A halted world or a refused list leaves only the probe.
