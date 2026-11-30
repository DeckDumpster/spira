# Operating

This guide is for the person who runs an installed harness day to day. It is organised by task: each
entry gives the command, what it prints, and what it refuses. It assumes the terms of
[concepts](concepts.md) (bead, dwarf, rune, round, ask, hold) and an installation made as in
[install](install.md). `<run>` is the run directory, `<releases>` the releases directory.

Every program below is in `<release>/bin` or `<release>/spira`. A shell that is not started by a unit needs
`SPIRA_TOML` set and those two directories on `PATH`; scripts refuse with
`spira: SPIRA_TOML is not set to an existing spira.toml` otherwise.

Most programs share one convention for answers from the stores: exit 0 means done, 1 no such row, 3
refused (the reason is on stderr and a retry will not help), and 2 "cannot tell" (the store did not answer;
nothing is known, and it must not be read as "no").

## Seeing state

**To open the cockpit:** run `cockpit.sh`. It heals or builds the terminal layout, starts the Concierge (the
operator's long-lived agent session) and attaches. The window has a session pane, an optional mail pane
and an ops pane running `lc-view tui`, a foldable tree of the loop's state. `cockpit.sh status` only
reports; `cockpit.sh --no-attach` repairs without attaching; `cockpit.sh --force` clears a wedged terminal
server. In the ops pane `j`/`k` move, `Tab` jumps between sections, `Enter` cycles a node between AUTO,
OPEN and COLLAPSED, and `q` quits. A value that could not be read shows as `?`, never as zero, and the
pane marks its data stale after five minutes without a refresh.

**To print the same view without a terminal layout:** `lc-view once` prints one frame, and `health once`
prints the collector's snapshot `<run>/cockpit.env` as text. If the frame is the single line
`lc-view: cannot read <path>: ... — is the scheduler running?`, the scheduler has not written the ops
document.

**To read beads:** `work read <bead-id>` prints one bead, `work list <filter flags>` lists beads by state
or label, and `work search <text>` finds a bead whose id you do not have. Each is one request to the
control store's service, checked against the caller's persona. For the lifecycle row alone,
`spira-lc show <bead-id>` prints it, `spira-lc state <bead-id>` prints the state in one word, and
`spira-lc history <bead-id>` prints its transitions. A bare `spira-lc list` is refused; ask for `--live`,
`--state S[,S...]` or `--ids a,b`.

**To see whether the loop is running:** `world status` says in words whether the world is running, halted
or draining. `world scheduler-status [--json]` exits 0 when the scheduler is running, 1 when it does not
answer and 2 when it is halted; the JSON form lists every task with its mode, last firing, lag and last
outcome.

**To see the dwarves:** `dwarves` prints the live dwarves, the fleet ceiling, the task pool and the total
they allow. `dwarves usage` prints CPU, IO, memory and disk per live dwarf, and
`dwarves usage bead <id> [--days N]` a bead's sessions and totals.

**To see why work is not moving:** `strand report [--json]` classifies every partition of ready work and
changes nothing. Kinds that need someone are `starved`, `stuck`, `stack-deadlock`, `cycle`,
`blocked-external`, `submitted-ungated`, `unrostered` and `<task>-silent`; kinds that only inform are
`held`, `world-drained`, `capacity-paused`, `pool-paused`, `throttled`, `fleet-saturated`, `waiting`,
`poisoned` and `sequenced`. Exit 2 means it could not classify.

**To see the pages:** `loom` serves read-only pages at the address in `spira.loom_addr`.

| Page | Shows |
|---|---|
| `/` | The state pipeline, live rounds with a progress bar each, dwarves. |
| `/stuck` | Beads that moved in the last day or are past their state's usual dwell, stuck ones first. |
| `/beads/<id>` | One bead's timeline and the rounds it was in; for an ask, its text. |
| `/rounds`, `/rounds/<repo>/<batch>` | Recent rounds; one round's members, passes, suite table and log tail. |
| `/dwarves` | Each running dwarf: persona, model, bead, phase, lease. |
| `/units` | Every user unit with a verdict, recent runs and success rates. |
| `/goodput` | The ops summary line and its sections. |
| `/factory` | Every state of every machine as a belt, with queues and their limits. |

## Filing work

Work enters through the filing contract, applied by `bead` (reached as `bead.sh`).

**To file a work bead:**

```
bead.sh file "<title>" --for <persona> --repo <name> [--priority N] [--body-file F] \
    [--depends-on <id>]... [--drafted-by <request>] [--express]
```

`--for` chooses the persona, and the lane labels come from that persona's rune; they are never set by hand.
The command writes the content and a lifecycle row, which is born `OPEN` and promoted to `READY` once the
bead's dependency edges are written, and prints the id. Refusals name their fix:
`bead: repo:<r> is not in the repo map`, `bead: repo:<r> does not admit lane <l>`, an identity guard when
the text names another repository, and, for a builder bead filed by the Concierge, a missing
`--drafted-by`. If the content was written and the row was not, the message ends with the repair,
`spira-lc create-bead <id> --ready`.

**To file a non-work bead** (a question, incident or proposal): `bead.sh file "<title>" --kind <kind>`.

**To change or retire a bead:** `bead.sh amend <id> [--note ...] [--priority N] [--append-body F]` changes
one nobody is working; `bead.sh amend <id> --live --note ...` sends the change to the dwarf working it,
which must answer before it can continue. `bead.sh drop <id> --reason <text>` retires one.
`bead.sh lint --all` checks beads against the contract and `bead.sh contract` prints it.

## Answering asks

An ask is a question the harness is waiting on you for. It is a bead, it arrives as mail in the operator's
mailbox, it appears in the ops pane's `decide` section, and it places an ask hold on the work bead it
concerns. Every ask states a default.

**To see open asks:** `mail list operator --unread`, or `spira-lc list-asks`. `mail read operator` prints
the oldest unread message and marks it seen.

**To answer by mail:** reply from the mail client. The reply is submitted over SMTP to the scheduler,
delivered to the asker's mailbox, and the scheduler's mail task then notes the answer on the ask and the
work bead, closes the ask and lifts the hold. The closing is published on `ask/<id>` and the bead's new
state on `bead/<id>/state`, which is how a waiting session learns of it.

**To relay an answer given in conversation:** `reply <bead-id> "<text>"`. It comments on the bead, sends
the threaded mail answer, lifts the hold and tells a live dwarf on the bead. `--default "<new default>"`
revises the ask's default instead, and is refused when the bead has no open ask. If the hold could not be
lifted it prints `reply: ask hold on <id> not lifted` and names the repair,
`spira-lc reply <id> answer-<id> <actor>`.

**To close an ask that no longer applies:** `resolve <ask-id> "<reason with evidence>"`. It closes the ask
and withdraws its hold. It refuses a work bead (`resolve closes an ask bead. To lift an ask hold on a work
bead use reply`).

The scheduler also closes an ask on its own when its stated clearing condition has become true or its
verification command passes.

## Stopping, draining and resuming

| To | Command | Effect |
|---|---|---|
| Stop everything now | `world stop --why "<text>"` | Writes `<run>/world.halted`, halts the scheduler, stops the work units and slays each live dwarf. The scheduler keeps running, halted, so it can report. `--round-drain` lets a round in flight finish. |
| Start again | `world start` | Removes the stamp and resumes the scheduler; effects held by the halt run in the order they were requested. |
| Let running work finish | `world drain [--until T] [--owner O] [--timeout SECS]` | Stops new work and waits for live dwarves. On timeout it prints `NOT DRAINED`, pages, exits 1 and leaves the stamp. `--reboot` marks the drain as preceding a reboot. |
| End a drain | `world resume` | Lifts the drain. `cockpit.sh resume` does this after a planned reboot. |
| Stop some lanes of one repository | `world pause --repo R [--lanes L] --reason T --until T` | Undo with `world unpause`. |
| Keep named beads from being claimed | `world pause --reserve <beads>` | Undo with `world unpause`. |
| Hold one repository's rounds | `batcher pause-set --repo R --by operator --reason T` | `pause-lift` resumes, `pause-show` prints. A `--by` other than `concierge` or `operator` is refused. |
| Suspend one unit or condition | `ctrl suspend <subject> --reason <text> --owner <bead> [--until YYYY-MM-DD]` | Repair tasks leave the subject alone. `ctrl resume <subject>` ends it; `ctrl list` prints all; `ctrl divergence` shows where the record and the units disagree. |
| Change the dwarf limits | `dwarves set <n>`, `dwarves unset`, `dwarves pool <n>` | Sets the fleet ceiling (`spira.max_live_dwarves`) or the task pool (`spira.max_dwarves`). |
| Pause for an account outage | `capacity.sh pause <seconds>`, `capacity.sh resume` | `capacity.sh status` says whether a pause is in force. |

`world stop` exits 1 with `stop INCOMPLETE` when the scheduler did not acknowledge the halt, or names a unit
that would not stop; repeat the verb once the cause is gone.

**To stop one dwarf:** `dwarf stop <bead> [--why <text>]` asks the live dwarf to stop at its next heartbeat.
`slay --bead <id> [--why T] [--keep-work] [--close REASON | --reopen]` stops it now: it kills the session,
saves the worktree and leaves the bead consistent. Exit 0 means the dwarf is stopped and the bead is
consistent, 1 that a step could not be done (the output names it), 2 a usage error or unknown bead.

**To put a dwarf on one bead regardless of the pool:**
`dwarf direct <rune> <bead> --by <who> --reason <why>`.

## Holds

A hold keeps a bead from being claimed or moved without changing its state. There are four kinds.

| Kind | Placed by | Lifted by |
|---|---|---|
| `ask` | A question about the bead: `work blocked`, or mail of kind `question` naming the bead. | An answer (`reply`, or a mail reply) or the ask's withdrawal (`resolve`). `unhold` never lifts it. |
| `poison` | The dwarf's teardown, when charged attempts on the bead reach the threshold (three unless set otherwise). | `spira-claim unpoison --bead <id> --cause <text>`, which lifts it and verifies the result. Diagnose first; `--dry-run` shows what it would do. |
| `wait` | A timed snooze: `spira-lc hold <id> wait "snooze-until:<epoch seconds>"`; the harness's own waits on other work. | The reconciler's hold sweep, once the recorded time has passed; `spira-lc unhold <id> wait`. |
| `manual` | A person: `hold.sh <bead-id>`, or `spira-lc hold <id> manual --purpose <sequence\|verify> --reason <text> [--review-by <date>]`. A manual hold must state its purpose: `sequence` waits for other work, `verify` vouches for the tip. | `unhold.sh <bead-id>`, or `spira-lc unhold <id> manual`. |

`spira-lc holds <bead-id>` prints the holds on one bead and `spira-lc list-held <kind>` every bead held by
one kind. The reconciler's hold sweep reports a hold nobody is acting on.

Lifting a `verify` hold from a bead in `REWORK` whose tip a gate or round ejected as red is break-glass: it
needs `--reason <why> --evidence <checks run on the tip> --evidence-tip <tip>`.

## Rounds

A round batches certified beads of a queued repository, tests the merged tree and lands it. The scheduler
cuts, drives and lands rounds through `batcher`; the commands below are for looking and for intervening.
Each `queue` verb takes the repository as an optional trailing argument.

**To see the round in flight:** `queue round status [<repo>]` prints `round=open|none`, the number of open
rounds and the head round's phase. `round-vm status` prints the state of the pool that runs passes. A
finished pass leaves one `<suite>.result` per suite and step in `<run>/rounds/<batch>.results/`, and the
round's end is in `<run>/rounds/<batch>.result`.

**To ask for a cut now:** `queue flush [<repo>]`.

**To open a round by hand:** `queue round open [<repo>] --by <actor> --members <id[:tip],...>`. A member
that cannot join is refused with `refused=<id> kind=...`.

**To run a pass:** `queue round certify <batch> --by <actor>`. Exit 0 is a judged pass; 4 means the pass
could not be judged (a harness fault, not a red); 75 that the machine was lost; 77 that it produced no
output; 79 that a pass is already running. `round-recert --batch <id> --repo <repo>` does certify-then-land
in a transient unit that survives its caller, and refuses a round that is not open.

**To eject a member:**

```
queue round eject <batch> <id> --by <actor> --reason <text> [--suites <csv>] [--red] [--harness-fault]
```

`--red` marks the member's tip as the cause of a red, so the same tip cannot re-enter; `--harness-fault`
says the member is not to blame. The bead returns to its dwarf with the evidence. `queue eject <id>` does the
same for the open round without naming the batch. An eject while a local pass is running is refused as
`PassRunning`.

**To put a returned bead's new tip back in the pool:**
`queue resubmit <id> --tip <40-hex> --by concierge --reason <why>`.

**To clear a red mark from a tip that was wrongly blamed:**

```
queue absolve <id> --by <concierge|operator> --reason <why> --evidence <checks> --evidence-tip <tip>
```

**To land a green round:** `queue round land <batch> --by <actor>`. It requires a certificate for exactly
the head's tree and refuses without one; certify the head first.

**To end a round without landing:** `queue round abandon <batch> --by <actor> --reason <text>`. Each
member goes back to the state its tip earns: certified, submitted, or rework for an ejected red tip.

**To hold and resume a repository's rounds:** `queue round stop --by <owner> --reason <text> --until
<condition>` and `queue round start --by <owner> --reason <text>`.

### Break-glass paths

Each path below goes around a judgement the loop normally makes, so each demands the evidence that
replaces it and records who acted.

| Path | Command | Evidence demanded |
|---|---|---|
| Land one bead by hand | `queue hand-land <id> --tip <40-hex> --by <actor> --reason <why> --evidence <checks> --evidence-tip <tip> --round <wait\|subvert>` | The checks run, on exactly the tip being landed. `--round` must say whether the landing waits for the open round or voids it. `--dry-run` shows the plan. |
| Absolve an ejected red tip | `queue absolve ...` (above) | The checks run and the tip they ran on. |
| Lift a verification hold on an ejected red tip | `spira-lc unhold <id> manual --reason ... --evidence ... --evidence-tip ...` | The same three. |
| Record a mend made by a person | `queue round mended <batch> <failure> --tips <id:tip,...> --checked <crate:x\|suite:y,...> --by <concierge\|operator> --evidence <checks> --evidence-tip <tip>` | What was re-run and on which tip. |
| Mark a bead landed from git proof | `queue settle-landed <id> --by <actor> --evidence-tip <sha>` | The commit on the landing ref. |
| Take the queue for yourself | `queue claim --reason <text> [--force]`, then `queue release` | A reason; the claim is recorded. |
| Run an unlanded commit | `release activate <sha> --hotfix "<reason>"` | A reason; the hotfix stands until landed or rolled back. |

## Releases

**To see what is running:** `release status [--json]` prints the current and previous release, and
`RUNNING UNLANDED <sha>: <reason>` while a hotfix stands.

**To activate:** `release build <commit>`, `release verify <sha>`, `release activate <sha>`. A failed
activation undoes itself and prints `activating <sha> failed, rolled back to <prev>`; anything it could not
restore is listed under `UNDO INCOMPLETE`.

**To roll back:** `release rollback`. Units that did not come up afterwards are each named with the
`systemctl --user start <unit>` that starts them.

**To check for skew:**

| Command | Finding | Exit |
|---|---|---|
| `skew check` | `NOT-LATEST`: a newer release exists. `MANIFEST-MISMATCH`: the tag and the release disagree. | 0 none, 1 a finding, 3 could not check |
| `skew units` | Installed unit files differ from what the release renders. | the same |
| `skew gap [repo]` | How many commits a checkout is behind its landing ref. | the same |
| `skew refresh [repo]` | Brings a checkout, or the running release, up to its landing ref. | 0 done, 1 declined or failed |

Exit 3 is never "no finding". See [install](install.md) for upgrades and hotfixes.

## Alarms and incidents

A detector that finds something tells you in one of four ways: an alarm (a retained value on the topic
`alarm/<key>` that stands while the condition is true), an incident bead (a work item, one per
reference), a condition record in the control store, or mail.

**To see what stands:** `incident list` prints open incidents and unfiled intake rows.
`spira-lc condition list` prints standing conditions. `watchtower --show` gathers and prints the host
sweep and changes nothing. `watchd status` prints one row per watched log with its unread count, and
`watchd peek [name]` prints the unread lines without marking them read.

**To clear or quiet one:** an alarm clears itself when its condition ends. `incident alarm --clear
<reference>` clears one by hand. `spira-lc condition ack` and `condition silence` acknowledge or silence a
condition without closing it. `incident retry [<reference>]` makes unfiled incidents eligible to file now,
and `incident collapse <dup> --of <keep>` marks a duplicate.

What the common findings mean:

| Finding | Raised by | Meaning | First thing to read |
|---|---|---|---|
| `alarm/watchdog` | `spira-watchdog` | The scheduler is down or its turns have stopped; restarts were tried. | `<run>/watchdog-incident.json`, `<run>/spira-runtime.log` |
| `sentinel-stale` | heimdall | The task that calls dwarves has not fired within its bound. | `world scheduler-status --json` |
| `gate-red-streak/<repo>` | heimdall | Several different beads failed the gate at one line: the landing ref is probably red. | The gate output of any of them |
| `gate-noverdict-streak/<repo>` | heimdall | Several beads ended with no verdict for one reason: the gate itself is broken. | The gate's log |
| `broker-down` | heimdall | The message broker refuses connections; nothing is delivered to sessions. | `systemctl --user status spira-broker-<instance>.service` |
| `builder-still:<bead>` | heimdall | A live builder has written nothing for too long. | `<run>/<bead>.log` |
| `incident:failed-unit-<unit>` | watchtower | A unit is in the failed state. | The unit's log under `<run>` |
| `incident:queue-throttle-stall` | watchtower | The landing queue is deep and not draining. | `queue round status`, `<run>/landing.log` |
| `incident:release-skew` | watchtower | Running programs come from a release other than the active one. | `release status`, `skew units` |
| `disk-room`, `pressure`, `oom-restarts` | watchtower | A standing host condition. | `watchtower --show` |
| `STRANDED <kind> <id>` (mail) | strand | Ready work has not moved past its grace period. | `strand report` |
| A reconciler mail to the Concierge | reconciler | A structural invariant stayed broken after its one remedy. | `<run>/reconciler.log` |
| Refused-event incident | refusal-watch | One lifecycle event is being refused repeatedly. | `spira-lc history <bead-id>` |

Some detectors only observe as shipped: kinds listed in `spira.reconciler_shadow_kinds` and landing-queue
classes whose `spira.czar_stage_<class>` is `shadow` are logged and not acted on. A task set to `observe`
in `spira.task_modes` records what it would have done. The owner of each condition is tabulated in
[detection and repair](components/detection-and-repair.md).

## Subscriptions

`spira-sub` delivers changes on bus topics into the Concierge's session as lines of the form
`[sub:<id>] <topic> k=v ...`. Every verb takes `--as <name>` and defaults to `concierge`.

| To | Command |
|---|---|
| See the set, the broker's state and whether the session is reading | `spira-sub list` |
| Subscribe to a topic filter | `spira-sub add <filter> [--note <text>] [--once \| --batch <interval>]` |
| Set a one-shot reminder | `spira-sub add --at <RFC 3339 instant> --note <text>` |
| Change delivery | `spira-sub set <id> (--now \| --batch <interval>)` |
| Remove one | `spira-sub drop <id>` |
| Watch deliveries without consuming them | `spira-sub follow` |

Useful filters are `alarm/#`, `ask/#`, `bead/<id>/state`, `round/<repo>/#`, `mail/<mailbox>/#` and
`release/active`. Exit 1 means the long-lived `spira-sub run` is not up (its unit is
`spira-sub@<name>`); exit 2 a malformed filter or unknown id. When `list` shows `broker DOWN`, standing
subscriptions are kept and resubscribed on reconnect. The topic families are tabulated in
[messaging and law](components/messaging-and-law.md).

## Statutes and runbooks

A statute is a standing rule put in front of every session; a runbook is a procedure for a known failure.
Both live in the planning store.

| To | Command |
|---|---|
| List or read statutes | `rule.sh list`, `rule.sh show <slug \| §N.M>` |
| Enact or amend one | `rule.sh enact <slug> "<text>" (--tool <cmd> \| --mechanism <bead> \| --tool none --reason <why>) --part <n>` |
| Retire one | `rule.sh retire <slug> --reason <why> [--replaced-by <slug>]` |
| Bring the generated book up to date | `rule.sh code --land`; `rule.sh code --check` reports drift |
| List or read runbooks | `sop list`, `sop show <slug>` |
| Find runbooks for an incident | `sop match <file>` (or `-` for stdin) |
| Write or retire one | `sop write <slug> <file>`, `sop retire <slug> --reason <why>` |
| Record that one was applied | `sop applied <slug> --bead <id> --check pass\|fail --held yes\|no\|unknown` |
| Check the whole shelf | `sop lint` |

`enact` refuses a statute that names nothing able to comply with it, has no `--part`, runs over 130 words
or duplicates one in force (`already in force as <slug>`). `--dry-run` validates without writing.

## Backups and restore

There are two stores. The control store (lifecycle rows, rounds, asks, the audit log) is one SQLite file
served by `spira-lc`. The planning store (bead content, statutes, runbooks) is a Dolt SQL server.

**Control store.** The server ships it continuously to the destination in `spira.lc_backup_url`: a
snapshot on a schedule and one run of commits per shipping tick between snapshots.
`spira-lc ship-status` prints the served store's head as JSON. To restore, stop the server and build a
store from local copies of a snapshot and the runs after it:

```
spira-lc admin-restore --snapshot <file> --revlog <dir> --out <path>
```

`spira-lc admin-drill --scratch <dir>` restores the newest local snapshot into scratch space, replays the
runs and proves the result equals an independent fold of the audited writes.
`world store-maintenance --owner <who> --why <text> -- <command>` stops the store, runs a command and
starts it again.

**Planning store.** `lc-backup.sh run` uploads each database's new table files and a manifest (the unit
`lc-backup.timer` runs it twice a day). `lc-backup.sh age` exits 0 while every database's newest good
backup is within `spira.lc_backup_max_age`. `lc-backup.sh drill` restores the newest uploaded manifest into
scratch space and compares row counts with the live store (weekly, by `lc-backup-drill.timer`). The upload
credential can only add objects, so fetching them back is done under your own identity. Then lay the files
out as a backup directory and restore it with the database's own tool:

```
spira-lc admin-dolt-assemble (--state <dir> | --manifest <file>) --files <dir> --out <dir>
```

When the data directory is RAM-backed (`spira.dolt_durable` is set), `store-persist` also keeps a copy on
local disk: `store-persist age` prints how old the newest finished pass is and exits 1 past its bound, and
the database unit runs `store-persist restore` before each start.

**Test registry.** `test-registry backup --out <file>` writes a consistent copy of the registry file; a
restore is that file copied back.

No destination, an unreadable stamp and an age past the limit are all reported as failures, never skipped.

## Files to read first

| File under `<run>` | Written by | Read it when |
|---|---|---|
| `spira-runtime.log` | the scheduler | A task is not running, or the scheduler restarts. |
| `world.halted`, `world.draining` | `world` | Nothing is being claimed; the text says when and why. |
| `watchdog-incident.json` | `spira-watchdog` | The scheduler was restarted from outside. |
| `cockpit.env` | the collector | A pane shows stale or missing values. |
| `dwarf-ledger.log` | `dwarf` | You need what each session did and how it ended. |
| `<bead>.log` | `dwarf` | One bead's sessions misbehave. |
| `landing.log` | `queue`, `landing-pass` | A branch was gated, cut, ejected or landed and you need the order of events. |
| `rounds/<batch>.results/`, `rounds/<batch>.result` | `queue` | A round is red or ended oddly. |
| `reconciler.log` | reconciler tasks | A remedy ran, or should have. |
| `release/history`, `release/machine/<sha>.json` | `release` | An activation or rollback went wrong. |
| `skew-refresh.log` | `skew` | A checkout or the release is not being brought up to date. |
| `loom.log` | `loom` | The pages do not load. |
| `cockpit-heal.log` | `layout ensure` | The cockpit keeps being rebuilt, or is not. |
| `spira-sendmail/` | `mail` | A reply was sent and nothing happened; a file here is an undelivered message. |
| `events.log` | `bead` | You want the recent operational events in order. |
| `law-book.log` | `rule` | A statute is in force but missing from the generated book. |

When several things are wrong at once, start with `doctor`: it reads most of these for you and prints one
line per fault with its remedy.
