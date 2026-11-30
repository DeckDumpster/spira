# batcher

`batcher` is a library of the decisions a round scheduler makes, with no input or output of its own. A round
is a batch of certified branches merged into one tree and tested together before landing. Deciding which
branches go in, in what order, and which member is to blame when the round is red are questions with exact
answers given the facts; this crate holds those answers as pure functions and as one loop written against
traits. It builds no program. [`batcher-cut`](../batcher-cut/README.md) supplies the facts and performs the
effects; the scheduler's batcher tasks in [`spira-runtime`](../spira-runtime/README.md) reach it through
`batcher-cut`. See [rounds and landing](../docs/components/rounds-and-landing.md) for the flow around it.

## Interface

The crate is used through its modules.

| Module | What it decides |
|---|---|
| `core` | round membership: `select_round`, the base-fix lane, `refuse_blocked`, `cap_round`, `topo_order`, `combine`, `should_cut`, stacking |
| `attrib` | which member owns a red suite, from reruns |
| `buildattr` | which member owns a red workspace build, from the compiler's errors |
| `pathattr` | which member owns a red, from the paths its output names |
| `unitattr` | which packages a red unit phase names |
| `mender` | what the next pass does, given what the menders concluded |
| `drive` | the attribution loop, `attribute_round`, over the traits `RoundRunner` and `RoundOps` |

`RoundRunner` is the machine that runs suites on a tree; `RoundOps` is everything else the loop needs done
(eject a member, file a report, record an event). It reads no configuration and no environment.

## State it owns

None. Every function takes its facts as arguments and returns a decision.

## How it works

### Choosing members

The pool is the set of candidate tips for one repository. `select_round` takes the pool and returns the
members of the next round. It is feature-first: the epic root of a bead is its id before the first `.`,
and the round is the feature whose root the most members share, at least two, with ties going to the lower
root. The round then holds those members, every pool member they stack on or that stacks on them,
transitively, and every express member; the rest wait for the next round. With no such feature the round is
the whole pool. A base fix, a bead that repairs a red landing ref, travels in its own lane ahead
of everything else. `refuse_blocked` drops a bead whose blocker is neither landed nor in the same round.
`topo_order` orders members so a bead stacked on another comes after it. `cap_round` bounds the size.
`combine` states the closure rule for merging: a member whose merge is empty because a dependent already
carried its commits stays in; one that is empty for another reason, or that conflicts, drops out.
`should_cut` says whether a round is owed now; without a trigger the scheduler waits.

### Attributing a red

A red round is narrowed to the member that owns each red, so only that member is sent back. The loop in
`drive` tries the cheap answers first.

1. `pathattr` reads the paths the failing output names and intersects them with each member's diff. One
   member touching them gives `auto-eject`; more than one gives `Ambiguous`.
2. `buildattr` handles a red workspace build. The compiler error names a file; the member that changed it
   owns the red. An error about something another member adds is a sequencing fact, and the caller is
   ordered behind the definer rather than ejected.
3. `unitattr` maps a red unit phase to packages and from there to members.
4. `attrib` settles what remains by rerunning. The suite is run again on the whole round: green means the
   test is flaky. Otherwise it is run on the base alone and once without each suspect. Green without member
   X means X owns the red; red on the base means the base is red; no green run means unattributed.
   Suspects whose diff touches the paths the suite covers are tried first, then the rest, each group in
   round order. Removing X also removes every member stacked on X. Once an owner is found, the runs still
   queued for that suite are cancelled. A run already in flight that also comes back green names a second
   owner, unless its removal set strictly contains an owner's: a prerequisite whose dependent is the owner
   is not blamed. A flaky red and a base red are charged to nobody and do not block the landing.

A rerun that the harness failed to run is a `Fault`, which is never read as green or red. If the base moved
since the cut, a red is unattributed and no owner was found, `RoundOps::base_moved` rebuilds the round on
the new base once; an unmoved base changes no input, so there is no retry.

The reruns are requested concurrently while the round's corpus is still running, so attribution adds little
wall time. `attribute_round` ends with a `RoundEnd`:

| End | Meaning |
|---|---|
| `Land` | the survivors are green and may land |
| `Emptied` | every member was ejected |
| `BaseRed` | the landing ref itself is red |
| `Blocked` | something is still red and unexplained |
| `Faulted`, `Stalled` | the runner gave no verdict, or stopped making progress |
| `RunnerDifference` | a suite is red on one runner and green on another |
| `Unconverged` | the probes ran out without an owner |
| `Abandoned` | the round was ended from outside |

### Menders

A mender is a dwarf assigned to one failure of a round. `mender` takes the menders' outcomes for a pass
(mended, returned to a member, environment, flaky, unsure) and returns what the next pass does: rerun,
eject the returned member and those stacked on it, or stop.

## How it fails

The crate has no error path an operator meets directly. Every undecidable case is a value: `Ambiguous`,
unattributed, `Unconverged`, `Blocked`. The caller turns these into a held round and a report. A `RoundOps`
call that fails ends the loop with `Blocked`, naming the call.

## How it is tested

Each module carries unit tests beside its code. `drive` is tested with scripted fakes for `RoundRunner` and
`RoundOps` that play out whole rounds: a lint red that names one member, a build red that sequences one
member behind another, a base that is red, runners that disagree. One test asserts the crate starts no
process. Nothing here touches git, a machine or a store.
