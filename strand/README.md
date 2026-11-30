# strand

`strand` answers one question: why is this work not moving? A bead can be ready and unclaimed for a dozen
different reasons, and most of them are correct behaviour: the world is drained, the fleet is full, the
bead is waiting on an answer. A few are faults. `strand` classifies every partition of work into named
kinds, repairs the one kind that has a mechanical fix, and escalates the kinds that have stood past a grace
period. The crate is also the home of the probes for whether a dwarf is alive, which several other crates
use. The sentinel's pass runs the check in-process (`sentinel/src/edge.rs`); the `strand` program gives the
same answers to an operator or a persona, and the `work` tool exposes it to the Ops persona.

## Interface

Program `strand`:

| Verb | Purpose | Exit |
|---|---|---|
| `report [--json]` (default) | Classify and print. Touches nothing. | 0; 2 when it cannot classify |
| `check [--dry-run] [--from <file\|->]` | Classify (or read a saved classification), then act and escalate. | 0; 2 when it cannot classify, has no run directory or cannot open its lock |
| `condition <partition:kind:id>` | Whether an escalated episode still stands. | 0 standing; 10 ended; 1 cannot tell |
| `throttle-state` | Print the queue throttle's state and detail. | 0 |
| `dwarf-alive <pidfile>` | Whether the lease in the file is still ahead of the clock. | 0 alive; 1 not |
| `dwarf-count <rune> [exclude-unit]`, `dwarves-live-total` | Print a live dwarf count. | 0 |
| `detect-livelocked`, `detect-incident-needs-builder`, `detect-invalid-closed`, `all-partition-members` | Print one detector's rows, or nothing. | 0; 1 or 2 on a fatal read |
| `close-reason [--detect \| --unfiled <prefix>] <reason>` | Bare: print the admitted phrase a close reason contains. | 0 found; 1 none |

A config key that does not resolve prints `FATAL <error>` and exits 1, as does an unknown argument.

Strand kinds and their dispositions:

| Disposition | Kinds |
|---|---|
| Act | `stale-blocked` (a bead flagged blocked whose blockers are all closed) |
| Escalate | `submitted-ungated`, `deferred-unescalated`, `throttle-unreadable`, `starved`, `empty`, `blocked-external`, `stuck`, `stack-deadlock`, `cycle`, `unrostered`, and `<task>-silent` for a scheduler task that has stopped ticking |
| Info | `held`, `world-drained`, `capacity-paused`, `pool-paused`, `throttled`, `fleet-saturated`, `waiting`, `poisoned`, `sequenced` |

Library modules: `classify` and `unrostered` (pure), `check`, `probe`, `detectors`, `closereason`,
`yield_report`, `state`, `model`, `config`, `timefmt`.

Registered config keys (`config`), read from `spira.toml` through `spira-config`: `SPIRA_RUN`,
`SPIRA_INSTANCE`, `SPIRA_RUNES`, `SPIRA_SCOPE_LABEL`, `SPIRA_ID_PREFIX`, `SPIRA_MAX_DWARVES`,
`SPIRA_MAX_LIVE_DWARVES`, `SPIRA_QUEUE_THROTTLE_RELEASE_AT`, `SPIRA_WORK_CLOSE_TYPES`, and the label keys
`SPIRA_ASK_LABEL`, `SPIRA_GROOM_ASK_LABEL`, `SPIRA_CI_LABEL`, `SPIRA_INCIDENT_LABEL`,
`SPIRA_NO_LOOP_LABEL`, `SPIRA_OPEN_CHILDREN_LABEL`, `SPIRA_QUEUE_WAIT_LABEL`, `SPIRA_SUBMITTED_LABEL`.

The rest are environment variables, not registered keys: `config` reads them from the process environment
and `spira.toml` cannot set them.

| Variable | Default when unset or empty |
|---|---|
| `SPIRA_STRAND_GRACE` | 900 (seconds); a value that does not parse also gives 900 |
| `SPIRA_CAPACITY_PAUSE` | none: no capacity pause file is consulted |
| `SPIRA_THROTTLE_STAMP` | none: no throttle stamp is consulted |
| `SPIRA_LABELS`, `SPIRA_EXCLUDE_LABELS` | none |
| `SPIRA_SYSTEMCTL` | `systemctl` |
| `SPIRA_CALL` | `systemd-run` |
| `BEADS_ACTOR` | `harness` |
| `SPIRA_HOME` | `$SPIRA_RELEASE/spira`, with `SPIRA_RELEASE` also taken from the environment |

Topics: `alarm/strand/<segment>`, one retained value per standing `unrostered` episode.

Output lines of `check`: `RECOMPUTED is_blocked — <id> ...` for a fix and `STRANDED <kind> <id> — <detail>`
for an escalation; log lines are `<UTC time> spira: <message>`. A pass that handled anything logs
`check: <n> stranded item(s) handled`.

A first argument that is not a verb means `report` and is read as a flag, so `strand --json` is
`strand report --json`.

`report` prints a header (`scheduler last pass: <n>s ago` or `never`, `live dwarves: <n>`, one line per live
unit), then either `no stranded work in [<partitions>]` or a table with the columns `PARTITION`, `KIND`,
`ID`, `DISPOSITION`, `AGE`, `DETAIL`, each row followed by its suggested action. `report --json` prints
one object: `live_dwarves`, `last_pass_seconds` and `strands`, each strand with `partition`, `kind`, `id`,
`disposition`, `age_seconds`, `acted_at`, `escalated_at`, `detail` and `action`.

`check --from` reads saved rows, one per line, as five tab-separated fields: kind, id, disposition (`act`,
`escalate` or `info`), detail, action. A line with fewer fields or an unknown disposition is ignored.

`throttle-state` prints `open`, `shut` or `unreadable`, a tab, and a detail. The throttle is open when no
stamp file is configured or the file does not exist, shut when its first line is not empty (the detail
carries the `depth=<n>` read from it and the release threshold), and unreadable when the file exists but
is empty or cannot be read.

## State it owns

| File | Format |
|---|---|
| `<run>/strands.json` | JSON map from `<partition>:<kind>:<id>` to `{first, acted, escalated}`, epoch seconds. |
| `<run>/strands.json.lock` | Held with a non-blocking exclusive `flock` for one `check`. |
| `<run>/strand-alarms` | JSON map from episode key to the alarm line that may be on the broker. Replaced whole on every change. |
| `<run>/events.log` | Appended to by `check::spira_event`, which the sentinel calls. |

The dwarf lease files that `probe` reads and writes belong to the dwarf's run directory.

## How it works

A partition is the set of beads one rune may claim, defined by labels. `check::classify_live` reads the
roster of partitions from the runes directory, the open beads and the closed beads they name, the
lifecycle rows, the live dwarf units, the capacity pause, the throttle stamp and the scheduler's last-pass
refusals, and hands them to the pure classifier. The result is one row per finding: a kind, a bead id or
`-`, a disposition, a detail and a suggested action. Beads that are READY with no rostered persona able to
claim them are judged separately (`unrostered`), and only when the lifecycle rows were read and the run was
not narrowed to one partition.

The store is read in bounded steps: the open beads; then every bead an open one names as a blocker or
parent and that the first read did not return, 500 ids to a request; then the children of each open epic
that so far has none. Closed beads are therefore read only by name, never as a whole history. A bead in
none of the answers is unknown, which is not the same as closed.

### The classification rules

The classifier works on one partition at a time over the whole store. A bead is a member of the partition
when it carries all of the partition's labels. The rules use these terms:

| Term | Meaning |
|---|---|
| moving | Its lifecycle row is WORKING, or it carries the submitted or queue-wait label, or it is in the partition's claimable set. The pipeline is carrying it. |
| parked | Its lifecycle row holds an ask, or its status is deferred. |
| poisoned | Its lifecycle row holds a poison. |
| delegated | It carries the open-children label: its deliverable is its own children. |
| progressing | Closed, moving, an epic, parked or poisoned; or open with at least one blocker that is not closed and is itself progressing. A bead absent from the store is not progressing, and neither is a ring of blockers. |
| unstarted | An open child in the partition that is not moving, parked, poisoned or delegated. |

Only an edge of type `blocks` blocks. Each open epic in the partition is judged from its children, which
are every bead whose parent is the epic, in any partition:

1. An epic with no children at all is `empty`. An epic whose children are all closed is complete and is not
   reported.
2. An epic with any open child that is moving is not reported.
3. Open children outside the partition are another partition's to watch. If none of the open children is a
   member, nothing is reported.
4. If no child is unstarted, the epic is `waiting` when some are parked, `poisoned` when some are poisoned,
   and not reported when all are delegated.
5. Otherwise each blocker of each unstarted child is sorted. A closed blocker does not block, wherever it
   lives. A blocker that is an epic is deliberate ordering ("start after that whole epic"). A blocker in
   the partition is internal. A blocker outside it is foreign when it is not progressing. A blocker absent
   from the store is unknown.
6. No blocker of any sort left, and yet nothing claimable: `stale-blocked`. The store's blocked flag is a
   cached value that can go stale, so the fix is to recompute it.
7. Any foreign or unknown blocker: `blocked-external`, naming the edges and which targets are not in the
   store.
8. Internal blockers only, none of them progressing: `stuck`.
9. Otherwise, edges onto epics: `sequenced`, which is informational. The stalls of the epic it waits behind
   are reported on that epic, in whichever partition watches it.

The remaining rules are per partition, not per epic:

- A deferred member with no ask held is `deferred-unescalated`, unless one of its blockers anywhere in the
  store is not closed. One whose `defer_until` is in the future is `held`, a timed hold that the store
  wakes by itself.
- A partition with claimable beads and no live dwarf gets exactly one row, the first that applies: the
  world is drained or halted (`world-drained`); the account is out of capacity (`capacity-paused`); the
  pool is set to zero (`pool-paused`); the throttle is shut (`throttled`); the throttle cannot be read
  (`throttle-unreadable`); every dwarf slot is held by other partitions (`fleet-saturated`); otherwise
  `starved`, with the scheduler's last-pass reason for the partition's runes appended.
- A ring of `blocks` edges among the partition's open members is one `cycle` row, named for its
  lowest id.
- A delegated parent with an open child whose lifecycle row is stacked on that parent is a
  `stack-deadlock`: each waits on the other.
- A member whose lifecycle row is SUBMITTED with no gate queued, claimed or filed for it is
  `submitted-ungated`.

A dwarf that died holding a bead is not a strand kind. The sentinel's stale-lease check
(`sentinel::checks::stale_leases`) finds a WORKING row whose lease has lapsed and records the holder as dead.

`check` applies the episode state under its lock. An episode is one row standing continuously; `state::apply`
ages each row from its first sighting and drops episodes no longer classified. `decide` then returns, in
this order:

| Step | When |
|---|---|
| `Skip` | The row is informational. |
| `DryRun` | `--dry-run`: log what would happen. |
| `Act` | The row has a mechanical fix that has not run in this episode. |
| `Skip` or `Hold` | Already escalated. An `unrostered` episode holds: its alarm is published again. |
| `Escalate` | The fix ran and the row persists, with `(the mechanical fix ran and did not clear it)`. |
| `Skip` | Younger than `SPIRA_STRAND_GRACE`. An `unrostered` row is not given the grace. |
| `Escalate` | Otherwise. |

The fix for `stale-blocked` sends `recompute-blocked` to the store. A `starved` row is re-read at raise
time: if the partition has a live dwarf by then, nothing is raised.

Escalation takes one of two forms. An `unrostered` episode is listed in `strand-alarms` and then published
as a retained value on its alarm topic; a later pass clears the topic once the episode has ended and
unlists it only when the broker took the clear. Every other kind is one mail of kind `alert` to the
`operator` mailbox, carrying the condition key `strand:<partition>:<kind>:<id>`, which the
`strand condition` verb answers for whoever tidies the mailbox. The subject is
`Spira: <id> is stranded (<kind>)` for a row about a bead and `Spira: the [<partition>] queue is stranded
(<kind>)` for a row about a partition; the body is the bead's content followed by a section headed
`WHY THIS IS ESCALATED`. Marks are written to `strands.json` as they
happen, so a pass that dies half-way does not repeat what it already did.

`strands.json` is rewritten whole by each `check` with exactly the rows seen in that pass, so a strand
that cleared and came back starts a new episode. `--dry-run` writes nothing. A pass that did not judge
`unrostered` keeps those episodes and publishes each listed alarm again. `check::observed` tells the
sentinel whether a pass has anything to do: every row it would act on or escalate, and every ended
episode whose alarm is still to be cleared. The sentinel runs no pass when that list is empty, so an owed
clear is counted as work.

Dwarf liveness has one signal: `write_lease` stores a deadline in the dwarf's pidfile and `dwarf_alive` is
true while that deadline is ahead of the clock; the pid is not consulted. Counting is separate:
`live_units` asks the unit manager for live dwarf units, and `dwarf_count` uses the unit list when dwarves
are started as transient units and live pidfiles otherwise. `holder_alive` defers to
`hel::reap::holder_alive`.

`detectors` holds scans that are not about partitions: beads released repeatedly with no progress
(`LIVELOCK` lines), incidents that need a builder and have none, and beads closed with a reason that does
not hold (`INVALID-CLOSED`, `UNFILED-FOLLOW` and `ALLOWED-IC` lines). `yield_report` summarises gate yield
for the sweep.

## How it fails

| Trigger | Result |
|---|---|
| Roster, open beads, live units or run directory unreadable in `classify_live` | `strand: cannot classify: <error>`, exit 2, nothing written. An unreadable input is never an empty graph. |
| No persona declares a partition | A warning; the classification is empty and `unrostered` is not judged. |
| Lifecycle rows unreadable | A warning; classification continues, no bead counts as moving, parked or poisoned, and `unrostered` is not judged, so no standing alarm is cleared. |
| Throttle stamp unreadable | The partition is `throttle-unreadable`, which escalates. |
| Another `check` holds the lock | `check: another instance holds the lock — declining ...`, exit 0. |
| Lock file cannot be opened; run directory unknown | A warning naming the cause, exit 2. |
| `strands.json` missing or not a JSON object | Read as empty: every row starts a new episode. |
| `strands.json` cannot be written | A warning; the pass continues, and marks may be lost. |
| `strand-alarms` unreadable or unparsable | Nothing is raised over it and nothing cleared: an alarm that cannot be listed could never be cleared. |
| Broker refuses an alarm or a clear | The episode stays unescalated, or the clear stays listed, for the next pass. |
| Mail to the operator fails | Not detected: the result of the send is discarded and the episode is marked escalated. |
| Bead context unreadable at escalation | The mail says so in place of the context. |
| `--from` file unreadable | `FATAL cannot read <file>: <error>`, exit 1. |
| `condition` when the state file is unreadable or not an object | Exit 1. A missing state file means ended. |

## How it is tested

Unit tests sit in every module: `classify` (24, kind by kind over hand-built stores), `detectors` (26),
`check` (21), `probe` (20), `yield_report` (12), `unrostered`, `model`, `state`, `closereason`, `config`,
`timefmt`, and one argument-parsing test in `main.rs`. The `check` tests cover `decide` for an unrostered
row inside the grace and a stuck row, the fix reaching the store door, a runner that cannot take the lock
declining while the episode is escalated once, an informational row never escalating, the operator mail's
arguments, `condition` while an episode stands and after it leaves, the alarm list being replaced whole,
and the submitted-ungated and silent-task rules. The `probe` tests cover store reads through a fake door
(a refused read is an error, not an empty store), unit counting with a stand-in `systemctl` (one that does
not answer is an error, not zero), the throttle stamp, and the roster.

Two integration tests need the `integration` feature. `tests/classify_live.rs` runs `classify_live` against
stand-in tools. `tests/watch_topics.rs` runs `check` against a test broker: one retained value while an
unrostered episode stands, a raise retried after the broker was down, a clear retried after a refusal, a
pass that did not look clearing nothing, and an unparsable alarm list left whole. Mail delivery is not
tested; the send is replaced or its result ignored.
