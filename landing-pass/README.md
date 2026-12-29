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

| Verb | 0 | 1 | 143 |
|---|---|---|---|
| `--pass` | the pass ran, or was skipped (world halted, lock held, no `pr` repository) | its lock could not be opened, or the repository map is unreadable | |
| `land` | the pass completed, whatever it moved, or another pass holds the lock | settings or the repository map could not be resolved; nothing was touched | stopped by `SIGTERM` or `SIGINT` |
| `halt` | halted; with `--dry-run`, a pass is running | no pass is running | |

`halt` takes its reason on stdin with `--reason-file -`, the form to use for text of any length.

The pass prints lines of the form `<UTC timestamp> spira: <message>`; per-branch lines begin
`CHECK6 <bead-id>:`. The gated pass's unit appends them to `<run>/landing.log`.

The land mode of a repository decides which pass walks it and how. `LandMode` here has one variant more than
the queue's: `Other(word)`, for a word it does not know, which is walked like `push` and never refreshed.

Configuration comes from `spira-config`: the repository map, `SPIRA_RUN`, `SPIRA_CERTIFY_PAR` (gates at
once), `SPIRA_HALT_GRACE`, `SPIRA_BATCHER_ENABLE`, `SPIRA_LAND_MAXSEC`, `SPIRA_LAND_GATE_RESERVE`,
`SPIRA_GATE_WORKER` (1: gates go through the gate queue; 0: the pass runs them itself),
`SPIRA_GATE_BACKOFF`, `SPIRA_NOVERDICT_MAX`, `SPIRA_NOVERDICT_CLASS_WINDOW`,
`SPIRA_DEFERRAL_ESCALATE_AT`, `SPIRA_REBASE_ESCALATE_AT`, `SPIRA_PR_REFRESH_MAX`, `SPIRA_VERDICT_TTL` and
the gate's own keys.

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
| 8 | closed without merging; nothing is recorded |
| 9 | a required check is red at the current tip; bead reopened |

## State it owns

All of it is under `<run>`.

| Path | What it is |
|---|---|
| `landing-pass.lock`, `landing.lock` | one pull-request pass and one gated pass at a time; a second pass started by hand declines and exits 0 |
| `landing.run` | the running pass: pid, start, and the repository, branch and phase it is at, read by `halt` |
| `landing.containers` | names of the test containers the pass's gates started, read by `halt`; removed on exit |
| `landing.interrupted` | written by `halt`: when, why, and where the pass was |
| `landing.status` | written on every exit of the gated pass, a signal included: `SP_LAND_AT`, `SP_LAND_RC`, `SP_LAND_BRANCHES`, `SP_LAND_MOVED` |
| `landing.progress` | one line per movement, read by the sentinel |
| `landing.cursor` | which repository the next pass starts with |
| `landing.deferred/<branch>` | how many passes in a row put the branch off; removed when the branch is visited |
| `landing-graph/<repo>` | remembered answers to "is this content on the base": the base commit, then one line per tip; read as empty when the base commit differs |
| `gate-backoff/`, `gate-exhaust/`, `gate-dead/`, `gate-judged/`, `certifies-nothing/`, `pass-refused/`, `content-settled/`, `unrounded-since/` | per-branch files: back-off (tip, until, release), no-verdict reasons, dead-gate counts, marks for gated, refused and settled tips. A back-off is removed by a gate verdict, by a release that did not write it, and by every gated pass once its `until` has passed or its bead is neither SUBMITTED nor REWORK |
| `worktree/.landing.<repo>` | the private worktree `push` mode merges in |

The status, run, cursor and deferral files are each written to a temporary file and renamed into place.
| `gate-worker/`, `gate-worker/claimed/<slot>/` | the gate queue: an inbox of requests, claimed requests, finished ones |

## How it works

### The pull-request pass

The pass skips everything if `<run>/world.halted` exists. It takes the lock and reads the repository map; an
unreadable map exits 1. A repository whose `land` lane is stopped is skipped. For each `pr` repository and
each `spira/*` branch whose bead has been handed on, it rebases the branch onto the landing ref, checks the
branch touches only that repository's files (confinement), force-pushes with a lease, opens the pull request
or refreshes the one that exists, and arms squash auto-merge, which `forge` does only on a base that
requires a status check; otherwise the pull request stays open and the log says why. On later passes it observes the result: merged
lands the bead, closed records nothing. The pull request's own CI is the gate; this pass runs none.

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

A `queue.forge` tip whose whole diff is on `SPIRA_QUEUE_TEXT_ONLY` is not gated: the pass records it
certified on its lint. A red lint sends it back to rework; a lint that could not run records nothing, and one
that fails to run `SPIRA_NOVERDICT_MAX` times in a row files one `lint-unrunnable` incident.

Gates run through the gate queue, a directory of request files that worker slots claim. The order is: base
fixes first, then beads marked express, then by priority, then the repository with the fewest gates
running, then oldest. At most `SPIRA_CERTIFY_PAR` run at once.

What the pass does with a gate's answer follows four rules.

- Only `FAIL` charges the branch. `BASE_FAIL` and `NO_VERDICT` never send a bead back, and a rebase that
  could not be attempted for a reason other than a conflict never does either.
- The bead is read again before acting. A bead that is no longer handed on when its gate returns is
  neither certified nor sent back.
- A verdict is recorded only for the tip that was gated. A branch that moved during its gate is logged and
  left for the next pass.
- A tip is judged once. A tip already certified, already refused, or backing off is skipped.

A red refused because it was withdrawn at that tip reopens nothing; the tip is gated again. A
`NO_VERDICT reason=host` puts its reason on the item and backs the tip off once. A second in a row at one tip
files one `gate-unjudged` incident carrying both outputs and holds the tip, across releases, until
`queue regate` or a new tip.

A run that ends with no verdict backs the tip off for `SPIRA_GATE_BACKOFF` seconds and is then gated again.
After `SPIRA_NOVERDICT_MAX` such runs in a row at one tip the pass files one `gate-unjudged` incident and
stops gating that tip until `SPIRA_NOVERDICT_CLASS_WINDOW` ends, the repository's gate reaches a verdict on
any branch, or the branch gets a new tip. The bead is not sent back and no attempt is charged, because a
gate that cannot judge is a fault of the harness. The exception is a gate that died or timed out running
the branch: at the second such death in a row (or the gate worker's `died-twice`) nothing is recorded yet. The pass
writes a case under `run/gate-death/` holding both deaths' phases, the log tail and the host's pressure, calls a
mender through the intake, and backs the tip off to `SPIRA_MENDER_DEADLINE_SECS`. A later pass reads the answer:
`branch` records the red with cause `timeout` and reopens the bead with the mender's diagnosis in the note; `host`
records `infra` with no reopen and no attempt charged; `unsure`, no answer by the deadline, or a mender that
could not be called take the ordinary no-verdict path above. A tip that moves meanwhile has no verdict recorded. A back-off names
the release that wrote it; one from another release is removed and the tip is gated again.

A `NO_VERDICT` with reason `certifies-nothing` means the repository declares tests its gate does not run. In
`queue.forge` mode the tip is admitted to its batch provisionally, with the batch's CI as its check; in
`queue.local` mode the bead stays submitted. Either way the tip backs off for the class window and no
incident is filed.

With `SPIRA_GATE_WORKER=0` the pass runs gates itself, up to `SPIRA_CERTIFY_PAR` at once, and three more
rules apply. Screening and every decision stay on one thread, applied one gate at a time in completion
order. A base fix runs alone: it starts only when no other gate of the pass is running, and nothing starts
beside it, because it is the change every other gate is judged against. A further gate starts only when
the host's admission pool has a free slot, so that no gate is started only to time out waiting. After each
completion the pass looks again for new branches, so a bead handed on mid-pass takes the next free slot.

A pass with a time limit never starts a gate it cannot finish: when it runs gates itself, and always in
`push` and `hold` mode, a gate starts only while `SPIRA_LAND_MAXSEC` minus the time spent is at least
`SPIRA_LAND_GATE_RESERVE`. Base fixes are exempt. The first branch refused a gate is the budget cut: the
pass stops that repository, writes its name to `landing.cursor`, and adds one to the deferral count of
every branch from the cut onward. A branch deferred `SPIRA_DEFERRAL_ESCALATE_AT` passes in a row is
escalated by mail.

In `push` mode a rebase conflict is first re-cut, replaying the branch's commits onto the new base; only a
real conflict reopens the bead. A re-cut that applies only some of the commits, or a bead that has
conflicted `SPIRA_REBASE_ESCALATE_AT` times, is escalated by mail as a rebase loop. A rebase that was
refused, rather than conflicted, is asked about and the bead is left alone.

The merge and push are tried up to three times. A rejected push counts as a lost race only if a fetch shows
the base moved; then the branch is rebased and the merge replayed. A rejection with the base unmoved, or
any other push failure, leaves the branch for the next pass. A merge that does not move the worktree's
head, or a branch that adds nothing once rebased, is logged as already landed and nothing is pushed. The
landing is a delivery the lifecycle store must record, so the pass asks the store first and, when it
cannot be reached, lands nothing and says so. After a push the delivery is recorded before anything else,
so the one fact that must survive a later failure is that the commit is on the base.

When the base itself is red, a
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
| a `gate-unjudged` incident, and a tip no longer gated | the gate ended without a verdict `SPIRA_NOVERDICT_MAX` times running at one tip | read the incident; a new tip, a verdict on any branch of the repository, or the end of the window resumes gating |
| a bead sent back with cause `timeout` | its gate died or timed out twice running at one tip and a mender judged the branch the cause | the note carries the mender's diagnosis and evidence; read the phase the gate died in |
| "landing: budget cut at ..." | the pass could not finish another gate inside `SPIRA_LAND_MAXSEC` | the next pass starts at that repository; a branch deferred repeatedly is escalated |
| "push failed ... rejected but ... did not move" | the remote refused the push for a reason other than a race | fix the remote's refusal; the branch is tried again next pass |
| "spira-lc is unreachable ... not landing" | the lifecycle store could not be asked before a `push` landing | restore the store; nothing was landed unrecorded |
| "landing: already running — skip" | another gated pass holds `landing.lock` | none needed |
| base incident filed | the landing ref is red | land a base fix; it is gated first |
| status code 143 | the pass was stopped by signal or `halt` | the next pass resumes from the cursor |
| the unit ends at `RuntimeMaxSec` | the pass outran `SPIRA_LAND_MAXSEC` | the interrupted record names where; the next pass continues |

## How it is tested

`src/tests.rs` drives both passes through recording fakes for git, the forge, the lifecycle store and the
gate. The merge-and-push of `push` mode runs against real temporary repositories. `tests/landing_tree.rs`
and `tests/no_fork_edges.rs` are integration tests, the second asserting the fork fence. Modules carry unit
tests for the gate queue order, back-off and screening. The transient unit and its time limit are exercised
only by the runtime's own tests.
