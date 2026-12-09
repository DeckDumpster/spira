### `hel.sweep` (c)

**Trigger:** No period or calendar; woken by `lifecycle/`, `planning/`, `readiness/`, `deliveries/`, the files it reads and a `pull_request` delivery, and observes when its files are delivered at start

**Reads:** Per repository: `spira/*` branches, their rows, worktrees and pull request tips

**Writes or publishes:** Sends a finished branch onward, marks content already on the base, closes on land, archives a branch under `refs/archive/`, frees or orphans worktrees (with a tar salvage), prunes worktree metadata

**Library:** `hel`

**On failure:** The pass has a 900 s budget in its carry; the remainder is resumed at once by the due the stopped pass arms. A send re-checks its witness mid-way. An archive whose read-back differs is refused. A tick with a pass in flight re-arms only.
