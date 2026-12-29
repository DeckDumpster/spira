# Rounds and landing

This group takes a finished branch and gets it onto its repository's landing ref, the branch that counts as
the repository's current state. A dwarf ends its work on a bead by handing on a branch named
`spira/<bead-id>`. From that moment no dwarf is watching the branch, and the crates here own it: they screen
it, gate it, batch it with others into a round, test the merged tree, land it, rebase the branches left
behind, and remove what is finished. The group also holds the one seam onto the forge, the code-hosting
service, because landing is where the harness most often has to ask it something.

The rule the group exists to keep is that nothing reaches a landing ref without a verdict on the exact tree
that lands. A gate judges one branch alone. A round judges several branches merged together, which is the
tree that will actually exist after they land.

## Land modes

Each repository in the registry carries a land mode, a word that says how its work reaches the landing ref.
The word decides which crates touch the repository at all.

| Mode | How a branch lands | Who does it |
|---|---|---|
| `push` (or empty) | gated alone, then its commits are merged into the landing ref and pushed | `landing-pass land`, or `queue submit` |
| `pr` | one pull request per branch, squash auto-merge armed where the base requires a status check; the pull request's CI is the gate | `landing-pass --pass` |
| `hold` | gated alone and recorded as "gated and held"; the landing ref is not touched | `landing-pass land`; an operator lands |
| `queue.local` | certified, batched into a round judged on this machine; a green round fast-forwards the local landing ref, and a publish pull request carries it to the forge later | `batcher-cut`, `queue`, `round-vm` |
| `queue.forge` | certified, batched into a round opened as one batch pull request; the forge's CI judges it and the merge lands it | `batcher-cut`, `queue`, `forge` |
| `queue` | another spelling of `queue.forge`, not a separate mode | as above |

`queue` and `queue.forge` are two spellings of one mode. The queue's parser reads both as one variant and
writes it back as `queue.forge`. A `[repo.<name>]` table writes only `queue.forge` (`queue` there is
refused); a repository map row may use either, and the registry's reader (`Registry::land`) answers `queue`
for both. `landing-pass` treats a word it
does not know as `push` without the checkout refresh. `queue.local` and `queue.forge` are together called
the queued modes.

## The main flow, for a queued repository

1. **Hand-on.** A dwarf pushes `spira/<id>` and its bead is recorded as submitted in the control store.

2. **Gate.** [`landing-pass`](../../landing-pass/README.md) finds the branch. The scheduler's
   `landing-start` decider starts it: its effect `sentinel-pass.landing_start`, which the host program runs, runs `landing-pass land` as one
   transient unit, and refuses while that unit is still active. (The scheduler's `landing` task is a
   different pass, `landing-pass --pass`, which handles `pr` repositories only.) The pass
   screens it (is the bead really handed on, is the content already on the base, does a live dwarf still
   hold it) and puts a gate request in its gate queue. A green gate records the tip as certified. The same
   can be done directly with `queue submit`. A repository's pool is its beads that are submitted or
   certified and not held; a tip that is still only submitted joins a round as a provisional member, unless
   it changes a path its repository's gate owns: those registered with `spira-config repo own` and the `own`
   lines of the landing ref's `gate.steps`. Such a tip joins only once its gate has passed it, whether the
   batcher cuts the round or someone opens or stages it with `queue round`. The pass queues that gate for each
   unheld submitted tip, so a deployment needs no producer of its own.

3. **Screen.** [`sift`](../../sift/README.md) judges each pooled tip once per tip and base: does it still
   merge, is it a duplicate of another tip, is it stacked on something in rework, does it break a
   repository policy. A tip that only fails to merge is first handed to
   [`rebase-stale`](../../rebase-stale/README.md), which rebases it in a scratch worktree, resolves
   mechanical conflicts by rule and gates the result. What cannot be fixed is sent back to its dwarf with
   the evidence.

4. **Cut.** [`batcher-cut`](../../batcher-cut/README.md) takes the screened pool and asks the
   [`batcher`](../../batcher/README.md) library which beads form the next round and in what order. It merges
   them into the round worktree and calls `queue round open`.
   A tip the landing ref already holds has nothing to merge. If a commit there names its bead, the bead is
   recorded landed; if none does, an untouched branch looks the same, so the bead goes back to its dwarf
   saying so.

5. **Certify.** For `queue.local`, `batcher-cut` runs the test corpus on the merged tree through
   [`round-vm`](../../round-vm/README.md), which places the pass on the host or in a virtual machine on the
   local hypervisor. The host runs one pass at a time: a pass placed there waits for the host slot, within
   the round's wall, and host pressure never moves it to a machine. A Mac's passes run in a Linux virtual machine on
   it, through [`round-lima`](../../round-lima/README.md). Its builds share a compiler cache
   served by [`sccache-dav`](../../sccache-dav/README.md). For `queue.forge`, [`queue`](../../queue/README.md) opens a
   batch pull request through [`forge`](../../forge/README.md) and the forge's CI runs the corpus.

6. **Judge.** If the pass is red, each red goes to its [`mender`](../../mender/README.md), which alone
   decides who caused it and asks for any rerun it needs. The batcher does what the mender answers: a
   returned member is ejected through `queue round eject` and goes back to its dwarf, and the survivors are
   judged again on only the suites that were red. With no answer the round is held. While a red's mender
   is still working, no further pass starts on the same member tips.

7. **Land.** `queue round land` requires a certificate for exactly the head's tree, then fast-forwards the
   local landing ref. Only a certificate written by a green round, or a lint-only one, counts; a gate's
   pass on a single branch does not certify a landing. For the harness repository it builds a release from
   the binaries the round itself built and activates it. For `queue.forge`, `queue verdict` reads the batch
   pull request's CI; on green with the base unmoved it fast-forwards the base by a push and records the
   landing.

   A land refused for a cause on the host, such as a REQUIRED setting left empty, keeps the round green.
   The batcher asks again until it lands, no other round of the repository lands first, and the
   `spira-round-land-waiting` rule pages with the cause. `queue round open` names unfilled settings
   when the round is cut. Members of a round that passed and did not land are cut alone before anything
   new joins them. `queue.forge` runs no release step before its base moves (CI judges, and a refused
   push leaves the batch open to be retried), so it needs none of this.

8. **Publish.** For `queue.local`, `queue publish` opens a pull request that carries the local landings to
   the forge. The verdict pass inside `queue step` settles it: green pushes the head to the forge branch and
   closes the pull request, red files one bead to fix forward. `queue publish-settle` deals with a publish
   pull request that has stalled (superseded, or its CI not started or needing a rerun) and then publishes.

9. **Catch up.** After a landing the queue starts `rebase-waiting`, which runs `rebase-stale` on each
   certified bead the landing left behind.

10. **Clean up.** [`hel`](../../hel/README.md) removes the landed beads' branches and worktrees. Every
    deletion goes through its chokepoint, which refuses while anyone holds the worktree and salvages
    uncommitted work first.

For `push`, `pr` and `hold` repositories only steps 1, 2 and 10 apply: `landing-pass` gates and lands, or
opens the pull request, itself.

## A round's states

A round is a record on the control store at `batches/<repo>/<id>`. Its state belongs to the batch machine
in the [`lifecycle`](../../lifecycle/README.md) crate; the crates here send events and the machine accepts
or refuses each one.

| State | Meaning | Leaves by |
|---|---|---|
| `STAGED` | prepared behind a running round | promote to `OPEN`; discard to `DISCARDED` |
| `OPEN` | open, no pass running | a pass starts: `CI_RUNNING` |
| `CI_RUNNING` | a pass is running | green: `GREEN`; red or incomplete: `ATTRIBUTING` |
| `GREEN` | the last pass was green on the current head | land: `LANDED`; base moved: `REBUILDING`; eject: `OPEN` |
| `REBUILDING` | the base moved; the tree is being rebuilt | a pass starts: `CI_RUNNING` |
| `ATTRIBUTING` | the cause of a red or missing verdict is being found | tree rebuilt: `OPEN`; a pass starts: `CI_RUNNING`; settle: `SETTLED` |
| `LANDED`, `SETTLED`, `ABANDONED`, `DISCARDED` | terminal | nothing |

A round can be abandoned from any state that is not terminal or `STAGED`.

## A pass's phases and verdicts

A pass is one run of the corpus on the round's current head. Passes are numbered, and each must be exactly
one more than the last.

| Phase | Starts when | What runs |
|---|---|---|
| `build` | the pass starts | clone, toolchain, image check, workspace build, lint, fences, unit and integration tests, release staging |
| `suites` | the suites boundary is recorded | the suite corpus, against the staged release; the test wall clock starts here |

A suite failure can be recorded only in the `suites` phase; each one opens a row for a mender, a dwarf
assigned to that one failure.

| Verdict | Meaning | Result |
|---|---|---|
| `green` | every step and suite passed | `GREEN`, and a certificate for the head's tree |
| `red` | a step or suite failed and the run was sound | `ATTRIBUTING`; owners are found and ejected |
| `incomplete` | no usable verdict: the machine was lost, gave no output, or hit the wall clock | `ATTRIBUTING`, nobody blamed; the pass is run again within limits |

Within a pass, each suite or step leaves a result whose first word is passing (`ok`, `skip`, `disabled`,
`skip-req`, `quarantined-red`) or blocking (`red`, `timeout`, `unreached`, `deferred`, `fault`).

## Members

| Crate | What it is | Document |
|---|---|---|
| `queue` | the merge queue: submit, the round verbs, landing, publishing | [README](../../queue/README.md) |
| `batcher` | round membership, and what a round does with a mender's answer | [README](../../batcher/README.md) |
| `batcher-cut` | the round scheduler: cuts, drives and finishes rounds | [README](../../batcher-cut/README.md) |
| `landing-pass` | the pass that gates handed-on branches and lands `push`, `pr` and `hold` work | [README](../../landing-pass/README.md) |
| `sift` | the screen applied to certified tips before a round takes them | [README](../../sift/README.md) |
| `rebase-stale` | rebases an unattended branch, resolving mechanical conflicts, and gates it | [README](../../rebase-stale/README.md) |
| `round-vm` | runs one pass on the host or in a local hypervisor machine and returns its results | [README](../../round-vm/README.md) |
| `round-lima` | runs a Mac's passes in a Linux virtual machine on it | [README](../../round-lima/README.md) |
| `sccache-dav` | the shared compiler cache store | [README](../../sccache-dav/README.md) |
| `hel` | the chokepoint for destroying worktrees and branches, and the sweep that uses it | [README](../../hel/README.md) |
| `forge` | the single seam onto the forge | [README](../../forge/README.md) |
| `broker` | narrow, audited access to forge data and short-lived credentials | [README](../../broker/README.md) |
| `batcher-pure` | What the batcher decides with no I/O: membership, pacing and attribution. | — |
| `cut-limits` | The store's request limits and the most members one round holds within them. | — |
| `round-codes` | The exit codes and words a round's steps say to their driver. | — |
| `worker-git` | Runs the git, gate-queue, round, landing and release reads and writes the scheduler asks for. | [README](../../worker-git/README.md) |

## A repository with a check policy

A `queue.local` repository may register, with `spira-config repo policy`, fast gate checks and full round
checks, and fixtures with registered digests. Its round runs each registered round check once on a round VM
(never the tree's declaration, which a member could rewrite), records a pass in the tree certificate under
the round identity and the fixtures' digests, and lands only on such a pass for the exact tree under the
identity in force. A change to the registered round checks or fixtures makes a green round unlandable until
`round certify` runs the current ones on it; a change to the gate checks alone does not. See `queue`'s
README, "A round of a repository with a check policy".

## Contracts with other groups

What this group needs:

- **[Lifecycle](lifecycle.md).** The bead states (submitted, certified, in delivery, landed) and the batch
  machine. Every state change here is an event sent through `spira-lc`; a refusal is an answer the caller
  must handle, not an error to retry blindly. An unreachable store stops cuts and makes `hel` refuse.
- **[Gates and tests](gates-and-tests.md).** The gate that judges one branch, the test container and its
  result files, the certificate record, the test registry's deny list, and the fences a round runs.
- **[Configuration and releases](configuration-and-releases.md).** The repository registry with each land
  mode, every `SPIRA_*` key, and `release build`, `verify` and `activate` for landing the harness itself.
- **[Runtime](runtime.md) and [runtime tasks](runtime-tasks.md).** The scheduler starts everything here:
  the landing passes, the batcher's local and forge passes, the sift pass, the queue step, the `hel` sweep
  and the pool drain. No crate in this group has a timer of its own.
- **[Stores](stores.md).** The control store that holds round records and leases.
- **[Messaging and law](messaging-and-law.md).** Mail for landing notices, pages and outage alarms.

What this group offers:

- **To [dwarves and work](dwarves-and-work.md).** A returned bead always carries evidence: the conflicting
  hunks, the gate's output, or the suites that implicated it. `broker` gives a dwarf a CI run's failures
  without giving it a credential.
- **To [detection and repair](detection-and-repair.md).** `<run>/landing.log`, the per-round result and
  event files, the retained topic `round/<repo>/<batch>` (which carries the running pass's progress) and the reap log are the records watchers read. Menders are opened by suite failures recorded on a round.
- **To [the cockpit](cockpit.md).** `round-vm status --json`, the pool's status section, `queue round
  status` and `batcher pause-show`.
- **To [intake](intake.md).** `broker token`, and the `forge` library as the only way to call the forge.
- **To every crate.** `forge::fork_scan`, the test helper that asserts a crate starts no process it has not
  declared, and `hel`'s chokepoint as the only permitted way to delete a worktree or branch.
