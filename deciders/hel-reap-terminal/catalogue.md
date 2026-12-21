### `hel.reap_terminal` (c)

**Trigger:** A holder record under the run directory written or removed, a file under the worktree root, a lifecycle row moving, or the scratch-age deadline of an unheld row-less entry; never closer than `SPIRA_RUNTIME_HEL_REAP_TERMINAL_SECS`

**Reads:** Worktrees and scratch entries of beads whose row is terminal

**Writes or publishes:** Destroys the worktree, removes scratch, prunes once per repository that lost one

**Library:** `hel`

**On failure:** Refuses a path outside the worktree root, a live holder or a working row. A symlink is unlinked, never followed. A halted world or a refused list leaves only the probe. A refusal answers the request rather than failing it, and the tree is not asked again until the reason changes.
