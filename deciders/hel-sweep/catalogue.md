### `hel.sweep` (c)

**Trigger:** No period or calendar; woken by `lifecycle/`, `planning/`, `readiness/`, `deliveries/`, the files it reads, the land-ref, `spira/*` branch and world-state topics and a `pull_request` delivery, at most every 90 s, and at an open pass's budget end

**Reads:** Per repository: `spira/*` branches, their rows, worktrees and pull request tips (the observe); the live rows holding an ask (a store read the decider declares)

**Writes or publishes:** Sends a finished branch onward, marks content already on the base, closes on land, archives a branch under `refs/archive/`, removes orphaned worktrees of finished or unnamed items (with a tar salvage), prunes worktree metadata

**Decider:** `deciders/hel-sweep`, whose rules the `hel` binary's sweep reads too; the runners are `hel`'s

**On failure:** The pass has a 900 s budget in its carry; the remainder is resumed at once by the wake the stopped pass asks for. Each repository's resume cursor is carried. A send re-checks its witness mid-way. An archive whose read-back differs is refused. A failed act is not planned again while its branch's tip, row state and land ref stand.
