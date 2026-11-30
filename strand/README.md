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
for an escalation; log lines are `<UTC time> spira: <message>`.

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
`strand condition` verb answers for whoever tidies the mailbox. Marks are written to `strands.json` as they
happen, so a pass that dies half-way does not repeat what it already did.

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
