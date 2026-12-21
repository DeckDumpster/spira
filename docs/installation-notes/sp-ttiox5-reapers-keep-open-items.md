# The reapers keep an unfinished item's worktree and branch

- `reap-stale` no longer removes a worktree for a merged branch, and `--idle-hours`
  (`SPIRA_RUNTIME_HEL_REAP_STALE_IDLE_HOURS`) now applies only to trees no item names, capped at 4 hours.
- The executor verb `hel.sweep.free_worktree` is removed.
