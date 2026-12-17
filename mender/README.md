# mender

`mender` is the tool a mender dwarf uses to judge one failing suite of a round (the batch gate run before
landing). When a round goes red, the lifecycle machine opens a mending row for the failing suite; the
mender persona must decide whether the failure is the work's fault, the environment's, or a flake, and
optionally repair it. This program gives that session its evidence and its only ways to answer. The
session reaches it as `work mender <verb>`, which the broker runs; `mender` calls `spira-lc` for the row
and git for diffs.

## Interface

One program, `mender <verb> <spec> […]`. The spec is a JSON document describing the failure: batch, pass,
suite, repository, base, the suite's output, the built tree and the member beads.

| Verb | What it does |
|---|---|
| `start <spec>` | Picks up the mending row for this suite with a deadline. |
| `pack <spec>` | Prints the evidence pack: the one `work test` run that checks a mend (the failing tests the output names, with their targets), the tail of the suite output, each member with the files it changed and its diff, environment-signature hits, the output of `paths` and `attribution` (not recorded on the failure), and each member's bead. |
| `diff <spec> <bead>` | Prints one member's diff against the base. |
| `bead <id>` | Prints a bead's text, comments, history and any design it names in the wiki. |
| `members`, `failures`, `passes`, `verdicts`, `landing` | Read-only views: round members, open mending rows, earlier passes, recorded verdicts, the base's recent commits. |
| `paths <spec>` | Per member, the changed paths the failure's output names, marking a match that is only the failing test's own file or the panic location. Recorded on the failure. |
| `attribution <spec>` | What each attribution tool finds for the failure, as every match in round order: compiler errors with touching and providing members, image recipe and runner changes, config key changes, assertion lines, lint findings, suite touches, resolution members. Evidence, not a verdict. Recorded on the failure. |
| `rerun <spec> --without <id>[,<id>…]` | Asks the round to run the failing tests without those members (and members stacked on them): green, red or no verdict, with the kept output. Waits for the answer or the mender's deadline; a rerun already made in the pass answers from it. Recorded on the failure. |
| `move <spec> <bead> <commit>` | Puts a mend commit on a round member's `spira/<bead>` branch: only by fast-forward from the tip the round recorded, by compare-and-swap, with a leftover worktree on the branch brought to the commit clean. Refuses a non-member, a commit not descending from the recorded tip, a branch that moved, a dirty worktree and a live holder, changing nothing. Recorded as a probe on the mending row; `outcome mended` reads the moved head as before. |
| `triaged <spec>` | Stamps the end of triage. |
| `diagnose <spec>` | Stores a diagnosis from stdin, kept in case the deadline returns the row. |
| `death <log\|pressure\|gates\|sccache> <case>` | For a gate that died twice, the case's evidence without judgement: each death's `ran=`, phases and log tail; the host's pressure recorded with each death; the other gate runs near each window; the sccache wedge check's answers near it. |
| `death verdict <case> <branch\|host\|unsure> [--evidence <text>]` | The one write for a dead gate: the diagnosis on stdin. `branch` and `host` are refused without evidence, and any answer after the case's deadline. |
| `outcome <spec> <kind> [--checks …] [--member <id>]…` | Records the verdict; the diagnosis is read from stdin. |

Outcome kinds: `mended`, `environment`, `flaky`, `unsure`, `return`, `unreached`. `unreached` says no member's change reaches the failing tests; its diagnosis names every member of the round, and it is refused for a `merge:` failure and for a red the round has already rerun once for unreachability. The pack's reach section reads, per member, whether its change reaches the failing tests' packages in the build graph, or says it cannot tell and why.

Config keys: `SPIRA_MENDER_DEADLINE_SECS`, `SPIRA_WIKI`, `SPIRA_METRICS_ENDPOINT`. Exit 0 on success, 2 on
any error, printed as `mender: <reason>`.

## State it owns

None. Every write is an event on the lifecycle machine's mending row.

## How it works

`start` calls `spira-lc mending pickup` with the batch, pass, suite and deadline. From then the row is
MENDING and the session has until the deadline. A compile step of the session's `work test` moves the
deadline later by the time it runs; `spira-lc serve` ends one whose `work test` process has gone. It
takes a begin only from a running `work test`, and one stretch of compiling stands outside the deadline
for at most `SPIRA_TESTENV_BUILD_HANG_SECS`. A whole-crate run (`work test -p <crate> --features integration`
on a committed tree) holds the deadline off from its first compile to its last test, for at most
`SPIRA_MENDER_CHECK_HOLD_SECS`, and is recorded on the row when it ends green with the commit it ran on.
`outcome mended` is refused for a crate the mend changes unless the row holds such a run whose commit
contains every mended tip; the refusal names the crate and the command.

A session that ends with its failure still open, however it ends, is replaced once: when its item leaves
WORKING the row goes back to WAITING. A second such ending, or an item dropped under its session, settles the row
`unsure` and ends the item. A replacement nobody starts is bounded by `SPIRA_MENDER_PICKUP_SECS` from the failure.

`pack` assembles evidence without judgement. It tails the suite output, lists which files each member
changed, and scans the output for three fixed signatures of an environment fault:
resource exhaustion (`EAGAIN`), a fixture server that never started, and a full disk. It carries the
`paths` and `attribution` output for the failure, so the mender does not call for either.

For a `merge:<id>` spec (a member's conflict at the cut, which carries a `merge` object: the member, the
commit it merges as second parent, the other side's beads and the conflicted hunks) `pack` prints the
hunks, the member's diff against the merge base, the other side's diff and both beads. `environment` and
`flaky` are refused, and a bare `return` names the member. A `mended` whose branch head is not a merge commit
is refused back to the mender and the row stays open; a merge that drops a line either side added is returned.

`rerun` leaves a request file in the failure's probe directory (`probes` in the spec) and waits for the round's batcher to
write the answer beside it; the batcher answers while it waits on its menders, through the same runner its own probes use.
The call and its answer are an event on the mending row, and an identical rerun later in the pass is answered from it.

`outcome` is the only write that ends the row. It validates the answer, stamps the end of triage if
`triaged` has not (a stamp the machine already holds stands), records the diagnosis, and then sends the verdict. `environment`, `flaky`, `unsure` and `unreached` are terminal events
carrying the diagnosis. `return` names the members at fault and requires the diagnosis to cite at least
one `<file>:<line>`; the named ids must be members of the round. `mended` means the session committed a
repair on a member's branch: it requires `--checks` naming what was re-run, each member's branch head must
descend from the tip the round certified, and the lifecycle machine decides whether to accept the new
tips.

## How it fails

| Trigger | Printed | Clears with |
|---|---|---|
| Empty diagnosis | `an outcome carries its diagnosis on stdin: …` | Supply text on stdin. |
| `--checks` with a kind other than `mended` | `--checks belongs to mended alone` | Drop the flag. |
| `--member` with a kind other than `return` | `--member belongs to return alone` | Drop the flag. |
| `return` without a `<file>:<line>` citation, or naming a non-member | refusal naming the rule | Cite the line; name members. |
| Unknown outcome kind | `… is not an outcome: mended \| environment \| flaky \| return \| unsure \| unreached` | Use a listed kind. |
| Row already settled | `no-op: … is already <state>; no event sent`, exit 0 | Nothing; the row was settled or returned. |
| `mended` branch head does not descend from the certified tip | refusal naming the member | Rebuild the repair on the certified tip. |

## How it is tested

Unit tests in each module run against a recording `World` trait object that stands in for `spira-lc` and
git: they pin the argv of every lifecycle call, each refusal, the signature scanner and the pack's member
selection. There is no integration test; the mending row's transitions are tested in the lifecycle crates.

See also [the group document](../docs/components/dwarves-and-work.md).
