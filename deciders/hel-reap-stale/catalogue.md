### `hel.reap_stale` (c)

**Trigger:** Cadence `SPIRA_RUNTIME_HEL_REAP_STALE_SECS`

**Reads:** Worktrees with no live holder, from the store and the holder records

**Writes or publishes:** Destroys each stale worktree; prunes only after a removal succeeded

**Library:** `hel`

**On failure:** The same refusals as `hel.reap_terminal`.
