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

- **An issue delivery**, or **a due the decider armed** once reached: every target is read whole.
- **The first ask after the observe's process starts**: any other wake asks offline, and the
  observe then reads whole each target it has not read since it started, and the rest from the
  held pages. A target whose read failed is asked again, unless the decider is retrying it.
- **A reopened issue whose beads have just all settled**: its reopen is read by the first wake
  that finds them so, and after that only on a delivery or a due.

Nothing else does: a store change, `store:*`, a sweep and a failed store write decide from the
store and the held pages.

## Dues

The rate limit's reset, the 3 h rate-limit alarm, and the retries of a failed read: the refs
fact, the observe, a repository's pages, the lifecycle rows of a reopened issue's beads, or a
departed issue no answer settled. A failing read is retried 60, 120, 240, 480 and 960 s after
each successive failure. After the fifth retry fails no due is armed, the read waits for the next
delivery, and a condition on `watch/intake.gh/<bead repo>` (`all` when it is no one repository's)
names it, the first failure's time and its error. The next good read lifts it.
