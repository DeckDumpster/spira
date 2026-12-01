# hel

`hel` is the one place where the harness destroys work: worktrees and branches. Every bead leaves a
worktree under `<run>/worktree/` and a branch `spira/<bead-id>`, and after the bead lands or is dropped
those must go. Deleting them is also the easiest way to lose work, so every deletion in the system goes
through this crate's chokepoint, which checks who holds the thing, saves what is unsaved, and logs what it
did and for whom. It is a library and a program. [`landing-pass`](../landing-pass/README.md) and
[`rebase-stale`](../rebase-stale/README.md) call the library; [`queue`](../queue/README.md) calls it to
remove landed branches; the `hel_sweep` task in [`spira-runtime`](../spira-runtime/README.md) runs the
sweep. It calls git, `spira-lc` and [`forge`](../forge/README.md). See
[rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The program is `hel`. Its sweep form walks every branch and worktree and disposes of what is finished:

| Flag | Meaning |
|---|---|
| `--all` | sweep every repository |
| `<bead-id>` or `<branch>` | sweep only that one |
| `--dry-run` | print what would happen |
| `--queue-only`, `--skip-queue` | only, or all but, the merge queue's branches |
| `--budget-secs N` | stop after N seconds |
| `--no-fetch` | judge against refs as they are |
| `--status-from FILE` | read forge answers from a file |

The sweep exits 0 when nothing failed, 1 when a deletion failed, 2 on usage or a missing context.

The chokepoint verbs are what other programs and shell shims call:

| Verb | What it does |
|---|---|
| `destroy-worktree <path>` | remove one worktree, after the checks below |
| `destroy-branch <branch> [--base REF]` | delete one branch, after the checks below |
| `reap-landed-branch <branch>` | delete a landed bead's branch; exit 2 means it is still certified and queued |
| `reap-terminal [--dry-run]` | remove the worktrees and scratch of beads that have ended |
| `reap-stale [--dry-run] [--idle-hours N]` | remove worktrees of finished beads that have sat idle |
| `prune <repo>` | prune git's worktree records |
| `salvage <id> <path>` | save a worktree's uncommitted work without removing it |
| `witness <id>`, `holder-alive <id>`, `hold-alive <pidfile>`, `stop-holder <id>` | ask who holds a bead's worktree; stop them |
| `worktree-of <branch> [<repo>]`, `caller`, `reaplog <verb> <id> [<detail>]` | plumbing |

Library entry points: `hel::verbs::{holder_alive, stop_holder, destroy_worktree, reap_landed_branch}` and
`hel::reap::{prune_worktrees, salvage}`.

Config keys: `SPIRA_RUN`, `SPIRA_REAPLOG`, `SPIRA_HEL_PACE_MS`, `SPIRA_SCRATCH_MAX_AGE_HOURS`. From the
environment: `SPIRA_HOME` and `GH_TIMEOUT`.

## State it owns

| Path | What it is |
|---|---|
| the file `SPIRA_REAPLOG` names | the reap log: one line per attempt, `REFUSED`, `REMOVING`, `REMOVED` or `FAILED`, naming the bead and the calling program |
| `<run>/reaped/<id>.<stamp>` | salvage: the uncommitted work of a worktree, saved before removal |
| `refs/archive/<branch>` | the tip of a branch that was removed but whose commits no other ref holds |

## How it works

### The chokepoint

Removing a worktree runs these checks in order, and any failure refuses the removal:

1. The path is under `<run>/worktree/`. Nothing else is ever removed.
2. Nobody holds it. The witnesses are a hold pidfile whose process is alive, a dwarf lease whose deadline
   has not passed, and a lifecycle state of working. If the lifecycle store cannot be reached, the answer
   is that somebody may be home.
3. Uncommitted work is salvaged to `<run>/reaped/`. A failed salvage aborts the removal.

Deleting a branch has its own checks. A bead that is certified or in delivery is never deleted; the refusal
is `certified-queued`. A branch that a worktree has checked out is refused. Unless the caller has already
verified it, the branch's content must be on the base: the test is whether the changes are present, not
whether the commits are ancestors, so a squash-merged branch passes. A stale git lock file left by a dead
process is recovered rather than treated as a failure.

### The sweep

`sweep::judge` gives every `spira/*` branch one disposition, a word that says what to do and why. The cases
are tried in this order:

| Condition | Disposition |
|---|---|
| content is on the base, with a commit naming the bead or a landed row | send: content landed |
| content is on the base, without that evidence | keep, or archive |
| superseded by another branch, and safe to drop | reap: superseded-safe |
| superseded, but ahead and merging cleanly | archive if the bead ended, else keep: superseded-unsafe |
| submitted, and a merged pull request's head equals the tip | reap: squash-merged |
| bead landed, changes not on the base and not landed under another subject | archive |
| bead landed otherwise | send: landed by another pull request |
| bead ended | archive |
| bead still open | keep: unlanded |
| no bead at all | orphan: the tip is parked at `refs/archive/<branch>`, read back, then the branch is reaped |

Only content decides. A branch is deleted when the base already holds every change it makes, never on a
tip comparison and never on the bead's status alone. The sweep fetches the base's remote first and ignores
a failed fetch, so an unreachable remote leaves a stale base; the branch then reads as unlanded and is
kept, which is the recoverable direction to fail in.

The sweep covers every registered repository. `--skip-queue` and `--queue-only` partition repositories,
never one repository's branches. A repository with no configured path, no git checkout there, an
unresolvable landing ref or an unreadable store gets a `SKIP` line and is not swept. A `spira/round-*`
branch names no bead and is skipped. A branch whose holder witnesses say it is occupied is `HELD` before
anything else is computed, and the forge is asked only after every local check has said no.

Before a content-landed branch that carried commits is deleted, the proof is recorded on the bead's
lifecycle row (`merge-tree:<base sha>`). After a successful delete of landed work the bead is closed on
land at the landing ref's commit. The chokepoint re-checks at the moment of deletion: a branch that became
held or queued since it was judged is reported (`HELD … (mid-send)`, or `SKIP … waiting for verdict`) and
is neither a failure nor counted as sent.

A second pass removes worktrees whose branch is gone; a run for one bead skips it. Each line of output
starts with what happened: `SKIP`, `HELD`, `KEEP`, `WOULD` (dry run), `SENT`, `REAPED`, `FAILED` or
`UNJUDGED`. A real sweep ends with `hel: <n> sent, <m> failed`; a dry run ends with the count of each kind.
`hel` with no arguments prints usage and exits 2.

### The reapers

`reap-terminal` judges every entry under `<run>/worktree/` from one listing of lifecycle rows, never from
branch dispositions. A listing that fails ends the pass with nothing removed.

| Entry | Decision |
|---|---|
| its name begins with a dot | keep: a harness tree |
| a person or process is using it (a keep marker, a live working directory) | keep |
| its row is in a terminal state | remove the worktree through the chokepoint |
| its row is in any other state | keep: a live bead |
| no row, younger than `SPIRA_SCRATCH_MAX_AGE_HOURS` | keep |
| no row, older | remove: scratch |

A git checkout due for removal is still kept when its HEAD holds commits that neither a landing ref nor
any branch or archive ref reaches, or when git cannot say. A worktree attached to its own branch holds
nothing unsaved, because the branch keeps the commits.

`reap-stale` applies three rules in order to each worktree: its bead is finished; or its branch is
already in the landing ref and the tree has been idle for an hour (the grace exists because a branch with
no commits is an ancestor of the landing ref the moment it is cut); or it has been idle for the idle
window (48 hours by default, at most 4 hours for a tree no bead names). Idleness is measured from the newest
modification of the tree's directory and of its git `HEAD` and index. It never removes a tree some process
has as its working directory, and removal is always the chokepoint's.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| `REFUSED` in the reap log, holder named | a dwarf, lease or pidfile holds the worktree | the holder ends, or `hel stop-holder <id>` |
| `REFUSED`, store unreachable | the lifecycle store did not answer | restore it; `hel` does not guess |
| `REFUSED certified-queued`, exit 2 from `reap-landed-branch` | the bead is still waiting for a round | it lands or is ejected |
| `REFUSED`, content not on base | the branch holds changes that never landed | land them, or archive deliberately |
| `FAILED` after `REMOVING` | salvage or the git removal failed | read the line; the worktree is intact |
| `UNJUDGED` in a sweep | git or the forge could not answer for that branch | the next sweep retries |
| sweep exit 1 | at least one deletion failed | the `FAILED` lines name them |
| exit 2 | usage, or no run directory | fix the call |

## How it is tested

`src/tests.rs` and the unit tests beside each module run the judgements on fabricated facts and the
chokepoint on real temporary git repositories, asserting both what was removed and what the reap log says.
`tests/scan_spawns.rs` bounds the processes a sweep may start. One test asserts the fork fence. The forge
is always a fake here.
