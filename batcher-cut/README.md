# batcher-cut

`batcher-cut` is the round scheduler. A round is a batch of certified branches merged into one tree and
tested together before landing; cutting a round means choosing its members and building that tree. This
crate reads the pool of certified beads for a repository, cuts the next round, drives it to a verdict,
ejects the members that own its reds, and hands the green result to the queue to land. It is the part of the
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
| `attribute <repo> --members id:tip,... --wt DIR --base SHA [--batch ID] [--after-pass DIR] [--confirmed]` | attribute a round whose corpus was red; prints a one-line outcome |
| `path-attribute <repo> --members ... --reds FILE [--record FILE]` | attribute from paths alone |
| `judgement-ci <repo> --suites ... --members ... --evidence ...` | attribute a red reported by forge CI |
| `pause-set`, `pause-lift`, `pause-show` with `--repo R --by concierge\|operator --reason T` | hold, resume and print a repository's rounds |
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
local rounds; `SPIRA_BATCHER_FORGE_ENABLE=0` holds forge batches. A few knobs are read from the environment
only: `SPIRA_BATCHER_ROUND_SLOTS`, `SPIRA_BATCHER_POLL_SECS`, `SPIRA_BATCHER_LAND_LOCK_ATTEMPTS` and
`SPIRA_BATCHER_LAND_LOCK_WAIT`.

## State it owns

| Path | What it is |
|---|---|
| `<run>/rounds-pace/<repo>/` | pacing files: the pause and who set it, fault counters, the round last paged as orphaned |
| the round worktree and the staged worktree under `<run>/worktree/` | the merged tree a round is judged on, reset at every cut |
| the attribution spool beside a round's results | `req/<job>.req` written here; `res/<job>/` and `res/<job>.done` written by `round-vm` |
| red-tip records | the tip at which a bead was last attributed a red, so the same tip is not taken again |
| attribution branches in the repository | temporary refs for rerun trees, removed after the round |

The round's own record belongs to `queue` and the lifecycle store.

## How it works

### One cut

`cut` runs these steps for one repository, in order.

1. It stops if the repository's rounds are paused or held, and refuses if `spira-lc` does not answer.
2. For a forge repository it first settles any batch left open by a mode switch.
3. It takes the repository's queue lock, waiting up to `SPIRA_QUEUE_LOCK_WAIT`.
4. It reads the certified pool and passes it through `screen::cut_pool`, which keeps only tips that
   `sift` has screened and passed.
5. `redtip::withhold` leaves out a bead whose tip has not moved since a red was attributed to it, and says
   so once.
6. The `batcher` library selects, filters blocked beads, orders and caps the members. Every bead left out
   is announced with its cause.
7. `should_cut` decides whether a round is owed. Without a trigger the cut ends with "no trigger". A forge
   repository with an open batch pull request waits for it.
8. `cut_new_round` fetches the base, resets the round worktree and merges the members in order. A member
   that conflicts with the base is handed to `rebase-stale`, at most once per base. A member that conflicts
   with a sibling is set aside. A round with the same members and tips as a round already known red is not
   cut again.
9. `queue round open` opens the round on the merged tree.

### Stabilizing

A round red on its own corpus is never sent on. `stabilize_round` runs the corpus on the round's machine
through `vm::VmRunner`, which starts `round-vm run --attr-spool` and reads results as they stream in. While
the corpus runs, the attribution loop from `batcher::drive` asks for reruns by writing requests into the
spool; `round-vm` answers on the same machine. Each owner found is ejected through `queue round eject` with
the suites that implicate it, and only those suites run again on the survivors. Suites are ordered longest
first, from recorded wall times, so the longest is not the tail the round waits on.

The outcome is one of: stable (the survivors are green), emptied (every member ejected, so the next cut is
owed at once), base red, blocked, or abandoned. If the corpus dies while installing the test container,
there is no red suite to follow, so the members are bisected on whether the install succeeds.

While one round runs, the next may be prepared behind it: the staged round is merged and built in its own
worktree, and promoted when the round ahead of it lands.

### Finishing

For a `queue.local` repository `finish_local_round` checks that every member is still on the record and that
the round's binaries are present, then calls `queue round certify` attesting the head the corpus ran on, and
`queue round land`. The binaries are never rebuilt at this point. For a forge repository `open_round_pr`
calls `queue batch open`, and the forge's CI judges the batch.

### Pacing

`pace` keeps each repository's rounds from thrashing. A cut that fails with a harness fault backs off, and
repeated faults stop the repository's rounds and page. A red holds the repository until someone lifts the
pause. An open round nobody is driving is re-driven after `SPIRA_BATCHER_ORPHAN_REDRIVE_SECS` and paged
once. A pause records who set it and why; `pause-lift` records who lifted it.

### Scheduler passes

`rounds-local` walks the queued repositories one at a time and cuts each. `rounds-forge` settles each open
forge batch and then cuts the next. They are separate so a long local round never delays a forge batch.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| `refused`, lifecycle store unreachable | `spira-lc` did not answer | restore the store; the next pass cuts |
| the cut ends "no trigger" | nothing requires a round yet | nothing; this is the idle answer |
| a bead announced as left out with a cause | uncertified, held, blocked, red tip, moved tip | act on the named cause |
| a harness fault from `round-vm` | the machine was lost, gave no output, or went over its cap | the cut backs off and retries; repeated faults pause the repository |
| the repository is paused | a red, repeated faults or a person | `batcher pause-lift --repo R --by ... --reason ...` |
| `queue round ...` exits 79 | a pass is already running on the batch | wait for it |
| the round is abandoned as refused | `queue round land` or `certify` refused twice for the same reason | read the refusal in the round's result file |

`pause-set` and `pause-lift` without a valid `--by` are refused and the pause is unchanged.

## How it is tested

Most tests sit beside the code and drive it through `gitport`, a process port with a fake that answers each
program call from a closure, so whole cuts run with no git, no machine and no store. `tests/git_real.rs`
runs the merge and rebuild logic against real temporary repositories. `tests/program_real.rs` runs the
built program. `tests/fence_green.rs` asserts the fork fence. `replay` and `replay_run` replay rounds saved
by `save-round`. `e2e` is an ignored test of about fifteen seconds that needs a stand-in `round-vm`. The
module `endpass` is compiled but nothing calls it.
