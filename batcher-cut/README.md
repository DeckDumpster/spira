# batcher-cut

`batcher-cut` is the round scheduler. A round is a batch of certified branches merged into one tree and
tested together before landing; cutting a round means choosing its members and building that tree. This
crate reads the pool of certified beads for a repository, cuts the next round, drives it to a verdict,
gives each red to its mender, does what the mender answers, and hands the green result to the queue to land. It is the part of the
flow that has effects: the decisions come from the [`batcher`](../batcher/README.md) library, and the
landing itself belongs to [`queue`](../queue/README.md). It builds the program `batcher` and is also a
library, used in process by the batcher tasks of [`spira-runtime`](../spira-runtime/README.md). It calls
`queue`, [`round-vm`](../round-vm/README.md), [`rebase-stale`](../rebase-stale/README.md),
[`sift`](../sift/README.md), `test-registry`, the gate and `spira-lc`. The group document is
[rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The program is `batcher`. Common flags are `--run`, `--db`, `--home` and `--round-vm` (another `round-vm`
program, for tests).

| Verb | What it does |
|---|---|
| `cut <repo>` | cut and drive one round for the repository |
| `rounds`, `rounds-local`, `rounds-forge` | one scheduler pass over every queued repository, or over one mode |
| `sift <repo>`, `sifts` | screen the certified pool of one repository, or of all |
| `pairs <repo> [--json] [<bead>]` | print a merge verdict for each pair of unlanded queued items (SUBMITTED, CERTIFIED, IN_DELIVERY, with a `spira/<id>` branch at the recorded tip) whose changed paths overlap: `merge`, `conflict` with its paths, `contains` naming the tip that carries the other, or `unknown` with git's error (exit 1). Computed against the current landing ref from git and the lifecycle rows only; `<bead>` keeps the pairs naming it; `--json` prints `{a, b, state_a, state_b, tip_a, tip_b, base, verdict, paths, outer, inner, error}` rows |
| `attribute <repo> --members id:tip,... --wt DIR --base SHA [--batch ID] [--after-pass DIR]` | attribute a round whose corpus was red; prints a one-line outcome |
| `path-attribute <repo> --members ... --reds FILE [--record FILE]` | attribute from paths alone |
| `pause-set`, `pause-lift`, `pause-show` with `--repo R --by concierge\|operator --reason T` | hold, resume and print a repository's rounds |
| `recut --repo R --batch ID --by concierge\|operator --reason T` | cut the members of round `ID`, ended without landing, once more and no others; refused, saying why, when a member cannot be cut; `T` says what changed |
| `save-round --repo R --batch ID --out DIR` | save a finished round as a replay fixture, with secrets removed |

| Exit | Meaning |
|---|---|
| 0 | done; for `path-attribute`, `verdict=auto-eject` and one `eject=<id><TAB><reason>` line per owner |
| 1 | refused or failed |
| 2 | usage |
| 3 | `path-attribute` only: `verdict=ambiguous` |

`find_repo` accepts a repository only when its land mode is `queue` (rounds on the forge) or `queue.local`
(rounds on this machine).

Configuration comes from `spira-config` through `env_from_cfg`: `SPIRA_QUEUE_DIR`, `SPIRA_FORGE`,
`SPIRA_BATCH_MAXPAR`, `SPIRA_BATCHER_WALL_SECS`, `SPIRA_BATCHER_STALL_SECS`,
`SPIRA_BATCHER_ORPHAN_REDRIVE_SECS`, `SPIRA_BATCHER_PAUSE_LIFT_SECS`, `SPIRA_QUEUE_LOCK_WAIT`,
`SPIRA_LC_TIMEOUT`, the memory keys `SPIRA_HYPERVISOR_MEM_MIB`, `SPIRA_ROUND_VM_MEM_MIB` and
`SPIRA_CI_RUNNER_MEM_MIB`, and the git identity. `SPIRA_BATCHER_ENABLE=0` holds the harness repository's
local rounds and no other repository's; `SPIRA_BATCHER_FORGE_ENABLE=0` holds forge batches.
`SPIRA_ROUNDS_PACING=1` runs each local cut through the pacing described below. A few knobs are read from
the environment only: `SPIRA_BATCHER_ROUND_SLOTS` (default `SPIRA_BATCH_MAXPAR` plus 4),
`SPIRA_BATCHER_POLL_SECS` (default 2), `SPIRA_BATCHER_LAND_LOCK_ATTEMPTS` (default 10) and
`SPIRA_BATCHER_LAND_LOCK_WAIT` (default 30 seconds).

## State it owns

| Path | What it is |
|---|---|
| `<run>/rounds-pace/<repo>/` | pacing files: `pause` (one line: `red:<epoch>` or `hold:...`), `state` (fault counters, the round seen undriven, the round last paged), `refusals`, `abandon-refused` |
| the round worktree and the staged worktree under `<run>/worktree/` | the merged tree a round is judged on, reset at every cut |
| `<run>/batch-results/<repo>-<round>/` | one round's working files: `corpus/` (streamed results), `spool/` and `round-vm.stderr`; removed and recreated at each run, older rounds pruned by the results retention |
| `spool/` in that directory | the rerun spool: `req/<job>.req` written here; `res/<job>/` and `res/<job>.done` written by `round-vm` |
| `<run>/sift/pairs/<repo>/<landing>-<tip a>-<tip b>.json` | one pair's verdict (`disjoint`, `merge`, `conflict`, `contains`) at that landing ref and those tips, read again while the triple is unchanged; a read removes the files of any other key. An `unknown` verdict is never kept |
| `<run>/batcher-red-tips/<repo>/<id>` | the tip at which a bead was last attributed a red, then `filed` once the bead was told |
| `<run>/batcher-left-out/<repo>/<id>` | `<cause-tag> <tip>` for a bead the last cut left out and has announced |
| `<run>/sim-seeds/<scenario>` | the next seed of that simulated world no round has played |
| `<run>/sim-base/<repo>` | a worktree of the repository, detached at the base of the round last played (or at a commit of a round being attributed), with its own `target/`; the simulator is built there |
| branches `spira/batcher-attr/<repo>-<round>...` in the repository | temporary refs for rerun trees, removed after the round |
| lines `QUEUE ROUND-PAUSE` and `QUEUE ROUND-PAUSE-LIFT` in `<run>/landing.log` | who set or lifted a pause, why, and how long it stood |

A local round's seeds play beside its suites: `worker-git`'s corpus and certify effects start `batcher seeds` (`seeds::before_landing`) as a unit of its own for the round's tree, and the certify unit runs `batcher seeds-gate`, which waits for that unit's verdict file by an inotify event under one deadline, then runs `queue round certify` only on `ok`. A green round lands at once; neither an effect nor the landing waits for the seeds. They play the next
`SPIRA_SIM_SEEDS` seeds of each world in `SPIRA_SIM_SCENARIOS` with the simulator built in the round's tree. A seed that
fails is played again on the base without the round's members. If the base passes it, the round is red: the certify leg fails,
naming the scenario, the promise, the seed and the first run's whole message, and nothing is filed. No pass ran, so the
attribution (`batcher attribute`) needs no deny list and asks no mender: it plays that run at the round tree's first-parent
commits (in `<run>/sim-base/<repo>`, bisecting) and returns the member whose merge first fails it, charged under the step
`sim-seeds`. The run is then played on the rebuilt tree, and the next member that fails it
leaves too; the rest are certified again once it passes. A red it cannot tie to one member (a commit that does not build, the round's
own commit, any failure of the attribution) ends the round `round-unjudged`, so those members at those tips are not cut
again on that base. If the base fails it too, the round goes on and one
item is filed for the scenario and promise (`incident.sh file`, its reference `sim-mistake:<scenario>:<promise>`), carrying
each seed, its detail and the replay command. Every item the batcher files (this one, a local red, a release not
activated, an undriven round, an unlanded round) carries `SPIRA_SKULD_LABEL`, so Skuld writes its cover sheet and a builder takes it; a later seed breaking the same promise in the same world is a note on the open
item with that seed, the replay command and the start of its detail. The row's `sim_filed` names each item's id; an answer
naming no item is a failed filing. At most `SPIRA_SIM_FILE_MAX` are filed in a
round; the rest are named in the round's `sim-round` row, which also lists the seeds played, those left unplayed (the
simulator did not build, or `SPIRA_SIM_WALL_SECS` ran out; their seeds are played by a later round), failures the base could not be played for (neither red nor filed) and any filing that
failed, which never changes the verdict. The round's counts reach `spira_sim_seeded_runs` and `spira_sim_failed_runs`
(`cause` is `round` or `older`), shown on the rounds dashboard.

It also appends one `round-attribution` row per red a mender was asked about to the time-series store through
`tsd-write`: repository, round, suite, outcome (`returned`, `flaky`, `environment`, `mended`, `unsure`, `unreached` or
`none`), owner (the members returned, else empty) and the seconds waited for the answer.

The round's own record belongs to `queue` and the lifecycle store.

## How it works

### One cut

`cut` runs these steps for one repository, in order.

1. It stops if the repository's rounds are stopped or a cut hold is placed, and refuses if `spira-lc` does
   not answer. The probe comes before the lock, so a refused cut has changed nothing.
2. For a `queue.local` repository it first settles any forge batch left open by a mode switch.
3. It takes the repository's queue lock, waiting up to `SPIRA_QUEUE_LOCK_WAIT`.
4. It reads the pool (see below) and passes it through `screen::cut_pool`, which keeps only tips that
   `sift` has screened and passed. `pairs::pairs` then gives every waiting pair's merge verdict, and
   `pairs::entangle` applies the entanglement rule (see below).
5. `redtip::withhold` leaves out a bead whose tip has not moved since a red was attributed to it, and says
   so once.
6. The `batcher` library selects, filters blocked beads, orders and caps the members. Every bead left out
   is announced with its cause.
7. `should_cut` decides whether a round is owed. Any non-empty pool is a trigger: there is no minimum count
   and no idle wait. An empty pool ends the cut with "no trigger". A forge repository with an open batch
   pull request waits for it; the open pull request is the only back pressure.
8. `cut_new_round` fetches the base, resets the round worktree and merges the members in order. A member
   that conflicts with the base or with an earlier member is resolved against that side by the shared
   resolver (`rebase_stale::merge_into`) and merged at its resolution, which later rebuilds of the round
   tree merge too. A member whose conflict no rule resolves stays in the round at its
   certified tip, out of the tree: `queue round open` opens its `merge:<id>` mending row, a mender is called on it,
   and the round's first pass is held until the last such row settles or `SPIRA_BATCHER_MEND_DEADLINE_SECS` passes. A
   mended member runs at its resolution tip; one the mender returns, is unsure of, or leaves open at the deadline is
   sent to REWORK uncharged (`no-rebase`, hunks and diagnosis on the bead) before pass 1. A round with the same members and tips as a round already known red is not cut
   again.
9. `queue round open` opens the round on the merged tree.

### The pool

The pool is every lifecycle row of the repository in state `SUBMITTED` or `CERTIFIED` that carries no hold
and whose tip is not its recorded ejected-red tip. A `CERTIFIED` row has a green gate. A `SUBMITTED` row
has none yet and is taken as a provisional member: the round's own corpus is the stronger trial, so a local
round does not wait for the gate. Three rules bound that:

- A provisional row that changes a file the gate definition on the landing ref declares its own stays out
  until its own gate has certified it. A definition or diff that cannot be read keeps it out too.
- A forge pool takes a `SUBMITTED` row only when its recorded reason says its gate certifies nothing. Any
  other is left out as `uncertified`, because the queue refuses a whole forge batch for one member it will
  not admit.
- A provisional member's own gate keeps running. Its red never stops or restarts a running pass. Before a
  round's corpus runs, each member whose row carries a gate red that bars its
  tip (any reason but a timeout or a failed rebase) and whose gate has not passed is ejected first, with the
  gate's own lines, and the survivors are merged again.

Two waiting beads whose branches conflict, or one of which contains the other, are entangled. A cut
takes an entangled pair together or neither: it keeps them whole through the feature selection and the
member cap, merges a containing bead after the one it contains, and resolves a mechanical conflict inside
the round. When the partner is out for a cause that clears with no agent's work (`no-sift`, `gate-unjudged`,
`uncertified`, `tip-moved`, or itself `conflict-partner`), the bead waits too, as `conflict-partner`.
A partner out for any other cause holds nobody. An entangled set larger than the cap is cut by order,
first `cap` members. Unreadable verdicts are printed and the cut proceeds with no entanglement.

A member whose blocker changes the round machinery is a separate case. When a bead's content blocker
changes a path the gate definition declares its own, and that blocker is in the same pool or has landed at
a commit the running release does not contain, the bead stays out of every round until a release carrying
the blocker is active. The release's own `round-vm` and `queue` would otherwise judge a tree that needs the
blocker's version of them. The rule applies only when the running release was built from this repository.
If the release, the definition or git cannot be read, the dependent stays out. A `LANDED` blocker with no
tip is judged from its landing proof, and one that cannot be judged is raised on `watch/in-force/<blocker>`,
as [queue](../queue/README.md) describes for `round open`.

With `spira.home_repo_ships_release` `false` the cut applies this rule to no member of the Home repository, and reads no ancestry against the running release.

### Left-out beads

Every pooled bead a cut refuses is named with its cause. The first time a given bead, cause and tip is
seen, the cut prints `batcher <repo>: <id> left out of the cut: <why> — <way back in>` on stderr and leaves
the same text as a note on the bead. The record under `<run>/batcher-left-out/` is written only once the
note is left, so a failed note is tried again on the next cut. A record whose bead the current cut does not leave
out is removed.

| Tag | Cause | Readmitted by |
|---|---|---|
| `held-<kinds>` | the row carries a hold | lifting the hold |
| `ejected-red` | the tip is a recorded ejected-red tip | a new commit, or `queue absolve` |
| `tip-moved` | the certified tip is not the branch tip | the gate certifying the new tip |
| `blocked` | a blocker has not landed and is not in the pool | the blocker landing, or the edge removed |
| `stacked-on-barred` | it stacks on a bead that is held, red at its tip or left out | that bead readmitted |
| `no-content-row` | the content store returned no row | a readable row |
| `refused-<kind>` | `queue round open` refused it at this tip and base; `in-force-unread` (like `held`, `state` and `no-row`) is not remembered | a new tip, or the base moving; an unremembered kind is asked again at the next cut |
| `no-sift` | the tip has no sift pass | a sift pass at the tip |
| `round-full` | the round reached its member cap | the next round |
| `outside-feature` | the round is a feature round it is not part of | the next cut |
| `gate-unjudged` | it is `SUBMITTED` and changes a path its gate owns (a path registered with `spira-config repo own`, or an `own` line of the landing ref's `gate.steps`), or what the gate owns or the diff could not be read | its gate passing at the tip; the landing pass queues that gate |
| `blocked-not-in-force`, `in-force-unread` | the round-machinery rule above | a release carrying the blocker (or containing the commit the line names); for a blocker whose row names no commit, a claim on `queue round open` / `stage` (see [queue](../queue/README.md)) |
| `uncertified` | `SUBMITTED` in a forge pool | its gate passing, or certifying nothing |
| `unjudged-solo` | it was in a local round that ended `round-unjudged`, and waits for a round of its own | a green round at this tip, or a new commit |
| `solo-round` | the local round being cut tries one such member alone | the next cut |
| `round-held` | the round it would join merged nothing new last time | a new tip or a change of members |
| `conflict-partner` | it conflicts with, or contains, a waiting bead that is out for a self-clearing cause | the partner joining a cut |

A bead withheld by `redtip::withhold` is announced the same way, once per tip.

### Stabilizing

A round red on its own corpus is never sent on. `stabilize_round` runs the corpus on the round's machine
through `vm::VmRunner`, which starts `round-vm run --attr-spool` and reads results as they stream in. Each run
names the repository with `--round-repo`, so a repository with a
[`round_executor`](../round-vm/README.md#a-round-executor) has its corpus and reruns there and nowhere else.
A rerun asked after the original pass was acknowledged runs on a home of its own, which the executor's
`round-vm run --no-corpus` sets up first; a `build=round` rerun of the survivors starts such a run when none
is serving.
Every
red goes to its mender through `batcher::drive` (see [a red](../batcher/README.md#a-red)); a failed
container install, a runner killed by a signal and an undeclared config key are reds like any other. Reruns
happen only when a mender asks: the request is served from the spool, on a tree holding the base and the
members the mender did not remove, committed on a `spira/batcher-attr/` branch. After an eject only the
suites that were red run again on the survivors.

The outcome is one of: stable (the survivors are green), emptied (every member left, so the next cut is
owed at once), held, blocked, or abandoned. A held round (a red nobody judged, or a stalled pass) does not
stay open: it is abandoned under the cause `round-unjudged`, which charges no member, and a member whose
branch moved past the round's tip is resubmitted at its head. No hold blocks the next cut of the same
members, so a real red goes to a mender again; the `unattributed` incident names the state reached and each
moved head.

A local round abandoned `round-unjudged` changes what is cut next. Each member it still held owes a solo trial
at the tip it was cut at: no local cut puts it in a round with other members until a round holding it at that
tip ends green, or its branch tip moves or the branch is gone. Nothing else lifts the mark, a landing included.
The free members (those that owe nothing) are cut without the owing ones, and one owing member alone, in turn.
A round of free members abandoned unjudged gives the next cut to an owing member; an abandoned solo trial leaves
the turn as it was. Owing members are taken earliest marked first (with a sift pass and no unlanded
prerequisite), and one whose solo cut is asked goes to the back whether or not a round opens. A side with no cut
that can be made gives its tick to the other, a free base fix goes ahead of any solo cut, and a cut counts for
the turn once it is asked for. A solo cut whose identity already ended unjudged on this base is not made: the
next owing member is taken, so a member abandoned alone waits for its base to move or a `batcher recut`. The
abandon text names each member, its tip and what readmits it. The oldest solo trial still owed is on the queue
and landing dashboard.

Every owner ejection first records the member's tip under `<run>/batcher-red-tips/`, whether or not the
eject is then accepted. A later cut leaves out a member whose tip equals the recorded one; a new commit
changes the tip and readmits it.

A cut also leaves out a member at a tip the queue records as red in a batch (`red-tips` under the repo's
queue directory), and every member stacked on such a tip: the same predicate `batch open` admits by.

The end of the corpus run is typed from the exit code of `round-vm`:

| Exit | Read as |
|---|---|
| 0, 1 | the corpus ran; the results decide |
| 4 | a red workspace build, or a merged config delta that cannot be applied |
| 2 naming an unknown suite | a suite list mismatch, reported as such and not as a harness fault |
| 2 otherwise, the wall-clock kill (124, 137), anything else | a harness fault: the round is not judged and no verdict is written |

`round-vm`'s stderr is kept in `round-vm.stderr` in the round's results directory, and every fault carries
its last 40 lines into the round's log. A wall-clock kill or an unreachable machine with no suite reported
is named as a lost machine, with no member implicated.

While one round runs, the next may be prepared behind it: the staged round is merged and built in its own
worktree, and promoted when the round ahead of it lands. A stage starts only when the hypervisor can hold
it: two round machines (`SPIRA_ROUND_VM_MEM_MIB` each) plus one CI runner (`SPIRA_CI_RUNNER_MEM_MIB`) must
fit in `SPIRA_HYPERVISOR_MEM_MIB`. An undeclared (zero) host or machine size never fits. A staged-round verb
that fails is logged and the cut goes on as if nothing had been staged.

### Finishing

For a `queue.local` repository `finish_local_round` checks that every member is still on the record and that
the round's binaries are present, then calls `queue round certify` attesting the head the corpus ran on, and
`queue round land`. The binaries are never rebuilt at this point. For a forge repository `open_round_pr`
calls `queue batch open`, and the forge's CI judges the batch.

### Pacing

`pace` keeps each repository's rounds from thrashing. Its state is per repository, so one repository's hold
never touches another's. A cut fails with a `CutError` whose kind is set where the failure is produced;
`classify` reads the kind and the local verdict the pass wrote, never the message.

| What the pass produced | Effect |
|---|---|
| a round that ran and ended red | the `pause` file is written as `red:<epoch>`; no cut while it stands |
| a harness fault with no verdict (`Infra`) | counted; the second in a row stops the repository's rounds |
| the same refusal of a round twice within 1800 seconds | the repository's rounds are stopped and the reason printed |
| a stale test image, a faulted attribution, a refused landing, a failed open | nothing is counted or paused |
| any other failure, or a cut that admitted nothing | the fault counters reset; the pass fails without pausing |

A round emptied because every member was ejected writes the verdict `recut`, which is not a red: no culprit
is left, so the next pass cuts the survivors.

A `red:` pause that has stood for `SPIRA_BATCHER_PAUSE_LIFT_SECS` is lifted by the batcher itself, once;
it does not lift a second one until a quiet cut has come between. A `hold:` pause is a person's and has no
age the batcher acts on. Stopped rounds are a scoped stop on the `rounds` lane, owned by `batcher`, and stay
until that stop is lifted.

An open round at the start of a pass is never cut again. If a driver holds it, the pass leaves it alone.
If none does for `SPIRA_BATCHER_ORPHAN_REDRIVE_SECS`, it is re-driven once through certify. A round that
cannot be re-driven, or that is undriven again after its one re-drive, is filed as one incident per batch.
Before that, the round watchdog reads the progress retained on the open round's topic (matched by head): a
phase older than its `cap` plus `SPIRA_BATCHER_ROUND_SLACK_SECS`, or a `pid` that no longer exists, is a
stalled pass. The batcher abandons the round (cause `stalled`), and the next pass cuts.
A pause records who set it and why; `pause-lift` records who lifted it and how long it stood.

### Scheduler passes

`rounds-local` walks the `queue.local` repositories one at a time and cuts each, so one local round runs at
a time. `rounds-forge` runs the queue's verdict on each `queue.forge` repository's open batch, arms its pull
request to merge, and then cuts the next. They are separate so a long local round never delays a forge
batch, and a repository only ever gets its own mode's steps. A forge pass runs no local check: CI on the
batch pull request is the gate. `rounds` runs both passes in order.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| `refused`, lifecycle store unreachable | `spira-lc` did not answer | restore the store; the next pass cuts |
| the cut ends "no trigger" | nothing requires a round yet | nothing; this is the idle answer |
| a bead announced as left out with a cause | one of the causes in the left-out table | the way back in that the line names |
| `another operation holds the lock (waited <n>s)` | the queue lock stayed taken past `SPIRA_QUEUE_LOCK_WAIT` | the next pass |
| a harness fault from `round-vm`, with the last 40 lines of its stderr | the machine was lost, gave no output, went over its wall clock, or exited outside its contract | the next pass cuts again; the second fault in a row stops the repository's rounds |
| `suite list mismatch, not a harness fault` | `round-vm` exited 2 naming a suite it does not know | make the suite list and the tree agree |
| the repository is paused | a red, or a person | `batcher pause-lift --repo R --by ... --reason ...`; a `red:` pause also lifts itself once after `SPIRA_BATCHER_PAUSE_LIFT_SECS` |
| `the round it would cut ... ended unjudged` as the no-cut reason | the only cut that could be made (same base, members and tips) already ended `round-unjudged`; logged on a tick that cuts nothing | a member's tip, the base or the member set changes, or `batcher recut`, which the reason names and which lifts no solo mark |
| `ROUNDS STOPPED <repo>: ...` | two faults in a row, or the same refusal twice | fix the fault, then lift the scoped stop on the `rounds` lane |
| `queue round ...` exits 79 | a pass is already running on the batch | wait for it |
| the round is abandoned as refused | `queue round land` or `certify` refused twice for the same reason | read the refusal in the round's result file |

`pause-set` and `pause-lift` without a valid `--by` are refused and the pause is unchanged.

## How it is tested

Most tests sit beside the code and drive it through `gitport`, a process port with a fake that answers each
program call from a closure, so whole cuts run with no git, no machine and no store. `tests/git_real.rs`
runs the merge and rebuild logic against real temporary repositories. `tests/program_real.rs` runs the
built program. `tests/fence_green.rs` asserts the fork fence. `replay` and `replay_run` replay rounds saved
by `save-round`. `e2e` is an ignored test of about fifteen seconds that needs a stand-in `round-vm`.
A library the crate calls starts its own children, which `gitport` never sees; unit tests keep those
library paths unconfigured so they start nothing.
