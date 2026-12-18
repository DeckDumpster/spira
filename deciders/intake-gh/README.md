# intake-gh

Which open GitHub issues of each registered repository become work, which are recorded as
untrusted and told to the operator, which tracked ones are noted, and which promoted records are
closed. A woken turn is given the store's GitHub refs, and the lifecycle rows of a reopened
issue's beads, as facts and asks the observe (`intake.gh.observe`, a request the group's runner
answers from GitHub, the page cache on disk, git config and the registry) about every target,
handing it the refs and what the carry holds of each slug. From the answer it asks for each
filing, note, close, digest, unverifiable-author mail and issue-topic publish, and holds the
refusals and waits as conditions. `src/judge.rs` is the decision over one answer; `src/wake.rs`
is the turn around it.

## What reads GitHub

Every read is made in a run a delivery or a due began, which the scheduler records `forge` or
`timer`.

- **An issue delivery**: the repositories it names are read whole, and every other target from its
  held page, as an offline ask reads it.
- **A retry's or the rate limit's due** once reached: every target is read whole.
- **A real start** of the scheduler, or of the observe's program once none of its instances is
  left: the wake that finds it asks offline, the observe answers that it owes a read, and the
  decider arms a due at once. That due's run reads whole each target not yet read; a target whose
  read failed is asked again, unless the decider is retrying it.
- **A reopened issue whose beads have just all settled**: the same way, its reopen is read by the
  run of a due armed at once, and after that only on a delivery or a due.

Any other wake asks offline, and an offline ask makes no request: it decides from the store and
the held pages. The program's instances share one record of what has been read, so a second
instance the host starts while the first is busy is not a start.

A read is out until it is answered or its 120 s deadline passes. A turn that finds a retry or an
owed first read held back by it arms a due for that deadline, so a read a restart dropped is made
again.

## Dues

The rate limit's reset, the 3 h rate-limit alarm, and the retries of a failed read: the refs
fact, the observe, a repository's pages, the lifecycle rows of a reopened issue's beads, or a
departed issue no answer settled. A failing read is retried 60, 120, 240, 480 and 960 s after
each successive failure. After the fifth retry fails no due is armed, the read waits for the next
delivery, and a condition on `watch/intake.gh/<bead repo>` (`all` when it is no one repository's)
names it, the first failure's time and its error. The next good read lifts it.
