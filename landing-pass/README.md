# landing-pass

`landing-pass` is the pass that walks every repository's finished branches and moves each one a step toward
its landing ref. A dwarf hands a bead on by pushing a branch `spira/<bead-id>`; from then on no dwarf is
watching it, so something must notice the branch, gate it, and land it or hand it to the merge queue. This
program is that something. It is started by the scheduler in [`spira-runtime`](../spira-runtime/README.md):
the `landing` task runs the pull-request pass, and the sentinel pass starts the gated pass as a transient
unit. It calls git, the gate ([`gate`](../gate/README.md)), [`forge`](../forge/README.md),
[`hel`](../hel/README.md) in process, [`queue`](../queue/README.md), `spira-lc` and the test container
tool. The group document is [rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The program is `landing-pass`.

| Verb | What it does |
|---|---|
| `--pass` or `pr` | the pull-request pass, over repositories in land mode `pr` |
| `land` | the gated pass, over repositories in land mode `push`, `hold`, `queue` and `queue.local` |
| `halt [--reason T \| --reason-file F \| -] [--dry-run]` | stop a running gated pass and clean up after it |
| `noverdict <id> <branch> <repo> <reason> <outcome>` | record a gate run that ended without a verdict; gate output on stdin |
| `ask-rebase-loop`, `land-subject <id>`, `pr-merged <repo> <branch>`, `conflict-note`, `other-beads`, `is-work-type <type>` | plumbing verbs used by shell callers |

A usage error exits 2. The gated pass runs under a transient unit with `RuntimeMaxSec` set from
`SPIRA_LAND_MAXSEC`.

The land mode of a repository decides which pass walks it and how. `LandMode` here has one variant more than
the queue's: `Other(word)`, for a word it does not know, which is walked like `push` and never refreshed.

Configuration comes from `spira-config`: the repository map, `SPIRA_RUN`, `SPIRA_CERTIFY_PAR` (gates at
once), `SPIRA_HALT_GRACE`, `SPIRA_BATCHER_ENABLE`, `SPIRA_LAND_MAXSEC` and the gate's own keys.

The pull-request step for one branch reports with an exit code:

| Code | Meaning |
|---|---|
| 0 | pull request opened or refreshed |
| 1 | push or pull-request creation failed |
| 2 | the branch touches files outside the bead's repository; bead reopened |
| 3 | rebase conflict; bead reopened |
| 4 | the bead is no longer closed |
| 5 | the confinement check was inconclusive; deferred |
| 6 | already submitted |
| 7 | merged; the bead is delivered |
| 8 | closed without merging; the bead is returned |
| 9 | a required check is red at the current tip; bead reopened |

## State it owns

All of it is under `<run>`.

| Path | What it is |
|---|---|
| `landing-pass.lock` | one pass at a time |
| `landing.run` | the running pass: pid and start, read by `halt` |
| the status file | the last pass's exit code, branches walked and whether anything moved |
| `landing.progress` | one line per movement, read by the sentinel |
| the cursor | which repository the next pass starts with |
| deferred records | `key=value` files for branches put off, with the reason |
| graph files, one per repository | remembered answers to "is this content on the base", keyed by base commit |
| per-branch files | no-verdict counters, back-off (tip, until, release), marks for gated, refused and settled tips |
| `gate-worker/`, `gate-worker/claimed/<slot>/` | the gate queue: an inbox of requests, claimed requests, finished ones |

## How it works

### The pull-request pass

The pass skips everything if `<run>/world.halted` exists. It takes the lock and reads the repository map; an
unreadable map exits 1. A repository whose `land` lane is stopped is skipped. For each `pr` repository and
each `spira/*` branch whose bead has been handed on, it rebases the branch onto the landing ref, checks the
branch touches only that repository's files (confinement), force-pushes with a lease, opens the pull request
or refreshes the one that exists, and arms squash auto-merge. On later passes it observes the result: merged
delivers the bead, closed returns it. The pull request's own CI is the gate; this pass runs none.

### The gated pass

The pass blocks termination signals and handles them on one thread, so a stop writes the status file with
code 143 and removes the run record before exiting. It takes the lock, writes the run record and walks the
repositories in a rotated order, starting from the cursor so no repository is always last.

First it settles rows: a bead recorded as submitted or certified whose tip is already an ancestor of the
landing ref is marked landed. Then, per branch, it screens. Each screen ends the branch's turn for this
pass:

- A landed bead's branch is removed through `hel`.
- A branch whose bead is not handed on, names another repository, or is terminal is left or cleaned up.
- A branch whose content is already on the base is settled once per tip, and only with evidence: a commit
  on the base that names the bead.
- A branch a live dwarf still holds is deferred.

What happens next depends on the land mode.

| Mode | What the pass does with a screened branch |
|---|---|
| `queue`, `queue.local` | gates a submitted tip and records it certified; the round lands it. A tip already a member of a round gets no gate. |
| `push` | rebases, checks confinement, gates, then merges the branch's commits into the base in a private worktree and pushes |
| `hold` | rebases, checks confinement, gates, and records "gated and held"; the base is not touched |

Gates run through the gate queue, a directory of request files that worker slots claim. The order is: base
fixes first, then beads marked express, then by priority, then the repository with the fewest gates
running, then oldest. At most `SPIRA_CERTIFY_PAR` run at once. A run that ends with no verdict is queued
once more; a second no-verdict holds the bead, backs the tip off and files an incident.

In `push` mode a rebase conflict is first re-cut, replaying the branch's commits onto the new base; only a
real conflict reopens the bead. A push that loses a race fetches and replays. When the base itself is red, a
green base fix is certified ahead of everything else, and otherwise one base incident is filed per
repository per pass. After the base moves, the surviving branches are rebased once. `SPIRA_BATCHER_ENABLE=0`
holds `push` branches.

The pass ends by refreshing checkouts of the `push` and `queue` repositories, ensuring units and reaping
build targets, then writing the status file.

### Halt

`halt` signals the pass named in `landing.run`, waits `SPIRA_HALT_GRACE` (30 seconds by default) and kills
it if it remains. It then stops the test containers the pass started, by name, removes unpushed
`spira/queue/*` branches other than the open batch's, and records why it halted.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| pass skipped, "world halted" | `<run>/world.halted` exists | remove the halt |
| exit 1, repository map unreadable | the registry cannot be read | repair the registry |
| a branch deferred every pass | a live dwarf holds it, or confinement is inconclusive | the dwarf ends; the next pass proceeds |
| bead reopened with a conflict note | a real rebase conflict | the dwarf resolves it and hands on again |
| bead held after two no-verdict gates | the gate produced no verdict twice at one tip | read the incident; a new tip clears the back-off |
| base incident filed | the landing ref is red | land a base fix; it is gated first |
| status code 143 | the pass was stopped by signal or `halt` | the next pass resumes from the cursor |
| the unit ends at `RuntimeMaxSec` | the pass outran `SPIRA_LAND_MAXSEC` | the interrupted record names where; the next pass continues |

## How it is tested

`src/tests.rs` drives both passes through recording fakes for git, the forge, the lifecycle store and the
gate. The merge-and-push of `push` mode runs against real temporary repositories. `tests/landing_tree.rs`
and `tests/no_fork_edges.rs` are integration tests, the second asserting the fork fence. Modules carry unit
tests for the gate queue order, back-off and screening. The transient unit and its time limit are exercised
only by the runtime's own tests.
