# intake-gh

Which open GitHub issues of each registered repository become work, which are recorded as
untrusted and told to the operator, which tracked ones are noted, and which promoted records are
closed. A woken turn is given the lifecycle rows of a reopened issue's beads as a fact and asks
the observe (`intake.gh.observe`, a request the group's runner answers from GitHub, the page cache
on disk, git config, the registry and the store) about every target, handing it those rows and what
the carry holds of each slug. The store is asked by exact reference (`content ref`), and only about
open issues not yet settled, so no item's text is read and a closed item costs nothing. From the
answer it asks for each
filing, note, close, digest, unverifiable-author mail and issue-topic publish, and holds the
refusals and waits as conditions. `src/judge.rs` is the decision over one answer; `src/wake.rs`
is the turn around it.

## What wakes it

An issue delivery, a due it armed, and only the changes that can alter its answer:
`github-refs/watermark` (a write to an item's GitHub reference, or to the labels or settling of an
item carrying one), `gh-closeout/`, `world/state`, the repository map and config files, the
observe's start file, and a filing refusal newly held, so that the next pass says it. A lifecycle
change such as a lease renewal wakes nothing.

`gh-closeout/` is written in the same transaction that settles a GitHub item, so a reopen is never
judged before the settling is visible. The closeout drain's own writes to it wake intake too, and
those passes change nothing. A settling to `DONE` writes no closeout: its store close moves
`github-refs/`.

## What reads GitHub

Every read is made in a run a delivery, a due or a look began, which the scheduler records `forge`,
`timer` or `look`.

- **An issue delivery**: the repositories it names are read whole, and every other target from its
  held page, as an offline ask reads it.
- **A retry's or the rate limit's due** once reached: every target is read whole. A list behind
  its delivery is read again this way.
- **A real start** of the scheduler, or of the observe's program once none of its instances is
  left: the wake that finds it asks offline, the observe answers that it owes a read, and the
  decider arms a due at once. That due's run reads whole each target not yet read; a target whose
  read failed is asked again, unless the decider is retrying it. A target, or the observe itself,
  whose retries are spent is read by that run too, once.
- **A look** (`world scheduler-look`) at this task or at all: every repository holding a read whose
  retries are spent is read whole, and every target when the observe's own are. With nothing
  spent it asks no more than any other wake.
- **A reopened issue whose beads have just all settled**: the same way, its reopen is read by the
  run of a due armed at once, and after that only on a delivery or a due.

Any other wake asks offline, and an offline ask makes no request: it decides from the store and
the held pages. The program's instances share one record of what has been read, so a second
instance the host starts while the first is busy is not a start.

A read is out until it is answered or its 120 s deadline passes. A turn that finds a retry or an
owed first read held back by it arms a due for that deadline, so a read a restart dropped is made
again.

## What settles an issue delivery

GitHub's list of open issues can run behind its deliveries. A delivery saying an issue was opened,
closed, reopened, deleted or transferred names the issue, and the carry holds the latest such saying
in `awaiting` until a whole read of the repository agrees: an opened or reopened issue is listed, and
any other is not. An opened issue the list lacks is also asked for by its number; if it is closed,
the wait ends and nothing is filed. One said to be closed or gone is dropped from a list still
showing it, so it is not filed. Other actions are not held against the answer.

A read that disagrees is a failing read under `<slug>#<number>`, on the retry dues below. It spends
one retry when first seen to disagree and one for each due reached, so a burst of deliveries spends
none of the rest. A different saying about the issue starts its retries again.

## Dues

The rate limit's reset, the 3 h rate-limit alarm, and the retries of a failed read: the observe, a repository's pages, the lifecycle rows of a reopened issue's beads, a
departed issue no answer settled, or a list that disagrees with a delivery. A failing read is retried 60, 120, 240, 480 and 960 s after
each successive failure. After the fifth retry fails no due is armed, the read waits for the next
delivery, look or restart, and a condition on `watch/intake.gh/<bead repo>` (`all` when it is no one
repository's) names it, the first failure's time and its error. The next good read lifts it.

An unsettled departed issue is counted under its own `<slug>#<number>`, with the latest reason:
its repository's pages were read, so new issues there are taken in. One past a probe's bound on
lookups has the reason `not asked` and which bound. It stays open in the carry, and
nothing is published of it, until GitHub says how it closed.
