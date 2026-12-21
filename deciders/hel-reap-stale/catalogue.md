### `hel.reap_stale` (c)

**Trigger:** A holder record under the run directory written or removed, a unit ending, a keep marker removed, or the lifecycle rows moving; `SPIRA_RUNTIME_HEL_REAP_STALE_SECS` is the least gap between two passes

**Reads:** Worktrees with no live holder, from the store and the holder records

**Writes or publishes:** Destroys each stale worktree; prunes only after a removal succeeded

**Library:** `hel`

**On failure:** The same refusals as `hel.reap_terminal`. A refusal answers the request rather than failing it, and the tree is not asked again until the reason changes.
