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
| `buildattr` | what a red build's errors name, and which members touch or provide it, as evidence |
| `pathattr` | which members' diffs hold the paths a red's output names, as evidence |
| `unitattr` | which tests and packages a red test phase names |
| `mender` | who leaves and which tips go in, given what the merge menders answered |
| `drive` | a round's reds, `attribute_round`, over the traits `RoundRunner` and `RoundOps` |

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

### A red

Who caused a red is decided by its mender, never by this crate. Every red goes the same way, in a round
of any size: `drive` asks the mender, serves the reruns the mender requests while it waits, does what the
mender answers and records the answer. `pathattr`, `buildattr` and `unitattr` are tools whose output the
mender reads; none of them ejects anyone.

| Answer | What the round does |
|---|---|
| returned | the named members, and those stacked on them, leave with the diagnosis |
| flaky | the failing tests are disabled; past the limit the round ends on the flips |
| mended | the round is rebuilt on the mended tips |
| unreached | the failing tests are rerun once on the round's own tree: green, the round goes on as if the red had been green and each test gets its open fix item, else a new one (no registry row, nobody charged); red, the red goes to a mender again with both runs, and a second `unreached` for it ends the round unjudged |
| environment, unsure, or none | the round ends unjudged: abandoned, nobody charged |

A mender row the deadline expired gave no answer, but its mender may have left a commit on a member's
branch. `RoundOps::carry_expired_mend` takes such a branch head as that member's tip, the round is rebuilt
and the red is run again; a red that is still red goes to a mender like any other. A head is taken only if
it was committed after the row was picked up, is built on the tip the round holds, and has nothing to report to the Concierge. With no
branch moved the round ends unjudged.

If the base moved under a pass, `RoundOps::base_moved` rebuilds the round on the new base once.
`attribute_round` ends with a `RoundEnd`:

| End | Meaning |
|---|---|
| `Land` | the survivors may land |
| `Emptied` | every member left |
| `Faulted` | a red has no answer that can be executed: the round is to be abandoned uncharged |
| `Stalled` | the pass stopped making progress: ended as `Faulted` is |
| `Blocked` | an eject was refused, or the round would not settle |
| `FlipLimit` | the round kept flipping on new tests |
| `Abandoned` | the round was ended from outside |

### Menders

A mender is a dwarf assigned to one failure of a round. `mender` takes the menders' outcomes for a pass
(mended, returned to a member, environment, flaky, unsure) and returns what the next pass does: rerun,
eject the returned member and those stacked on it, or stop.

## How it fails

The crate has no error path an operator meets directly: a red it cannot act on holds the round
(`Faulted`) and files a report.

## How it is tested

Each module carries unit tests beside its code. `drive` is tested with scripted fakes for `RoundRunner` and
`RoundOps` that play out whole rounds: a lint red that names one member, a build red that sequences one
member behind another, a base that is red, runners that disagree. One test asserts the crate starts no
process. Nothing here touches git, a machine or a store.
