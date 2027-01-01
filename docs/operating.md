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
operator's long-lived agent session) and attaches. The window has a session pane
and an ops pane running `lc-view tui`, a foldable tree of the loop's state. `cockpit.sh status` only
reports; `cockpit.sh --no-attach` repairs without attaching; `cockpit.sh --force` clears a wedged terminal
server. In the ops pane `j`/`k` move, `Tab` jumps between sections, `Enter` cycles a node between AUTO,
OPEN and COLLAPSED, and `q` quits. A value that could not be read shows as `?`, never as zero, and the
pane marks its data stale after five minutes without a refresh.

**To bring the cockpit and the Concierge back, or give the Concierge a fresh session:** run `ensure-cockpit`,
linked into `~/.local/bin` by `spira-install` through `<releases>/current`, so one activation moves it. It
needs `SPIRA_TOML` and `SPIRA_RELEASE` from your login environment and refuses naming the one that is
missing. `ensure-cockpit up [--no-attach] [--force]` waits out a rotation in flight, resumes a world drained
for a planned reboot, repairs the cockpit and ends with the Concierge's pane attached, or exits 1 saying
why there is none. `ensure-cockpit rotate [--force] [--dry-run]` writes the handoff, then replaces the
Concierge with a fresh session in a unit of its own and returns at once; it refuses, naming the offenders,
while round work runs inside the session unless `--force`, and alerts you when the fresh start fails or the
new session does not confirm its handoff. Never follow it with `up`. `ensure-cockpit status` changes
nothing and reports the release, world, resume id, cockpit, whether a dead session holds the session scope,
and the last rotation. Progress of a rotation is in `<run>/concierge-notes/detached/rotate.log`; its record is
`<run>/concierge-notes/rotations.jsonl`. To do this from another machine, see [the remote cockpit](#the-remote-cockpit).

**To print the same view without a terminal layout:** `lc-view once` prints one frame, and `health once`
prints the ops pane's tree, with the pane's saved fold state, at the size asked. If the frame is the single line
`lc-view: cannot read <path>: ... — is the scheduler running?`, the scheduler has not written the ops
document.

**To read beads:** `work read <bead-id>` prints one bead, `work list <filter flags>` lists beads by state
or label, and `work search <text>` finds a bead whose id you do not have. Each is one request to the
control store's service, checked against the caller's persona. For the lifecycle row alone,
`spira-lc show <bead-id>` prints it, `spira-lc state <bead-id>` prints the state in one word, and
`spira-lc history <bead-id>` prints its transitions. A bare `spira-lc list` is refused; ask for `--live`,
`--state S[,S...]` or `--ids a,b`, and narrow with `--repo NAME` or `--hold poison|ask|wait|manual`.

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

**To see the pages:** `loom` serves pages at the address in `spira.loom_addr`.

**To answer from a phone:** keep `spira.loom_addr` on loopback, publish it with `tailscale serve`, and set
`spira.operator_login` to your tailnet login. Every page's top bar links to `/waiting`.

| Page | Shows |
|---|---|
| `/` | The state pipeline, live rounds with a progress bar each, dwarves. |
| `/stuck` | Beads that moved in the last day or are past their state's usual dwell, stuck ones first. |
| `/beads/<id>` | One bead's timeline and the rounds it was in; for an ask, the question, what was said on it, and the answer and ask-back forms. |
| `/waiting` | The questions waiting on you, oldest first. |
| `/rounds`, `/rounds/<repo>/<batch>` | Recent rounds; one round's members, passes, suite table and log tail. |
| `/dwarves` | Each running dwarf: persona, model, bead, phase, lease. |
| `/units` | Every user unit with a verdict, recent runs and success rates. |
| `/goodput` | The ops summary line and its sections. |
| `/factory` | Every state of every machine as a belt, with queues and their limits. |
| `/api/stuck`, `/api/states`, `/api/lifecycle`, `/api/dwarves`, `/api/units`, `/api/ops`, `/api/goodput`, `/api/factory` | The same data as JSON. |

**To see one gate:** `gate status <bead>` prints the state of the bead's gate, and
`gate cancel <bead> [--why <text>]` stops it.

**To see which failures keep recurring:** `census [--with-suppressed]` ranks failure classes by frequency;
classes that already have an open remedy are left out unless the flag is given.

**To check the Concierge:** `concierge.sh status`.

Each kind of state has one owning command, and the commands in this guide are those. Do not read state
from the files, logs or process lists another component owns: their formats are private to it.

## The remote cockpit

The cockpit runs on the worker, the machine Spira is installed on. From a laptop (macOS or Linux, with `ssh`
and no Spira) you open it over plain `ssh`.

**On the worker** there is `cockpit-remote`, linked into `~/.local/bin` by `spira-install` through
`<releases>/current`. It needs no login profile: it takes its release from where it sits and its config from
the usual place, or from `SPIRA_TOML`.

| Worker command | Does |
|---|---|
| `cockpit-remote` or `cockpit-remote attach` | Builds or repairs the cockpit and attaches this terminal to it. |
| `cockpit-remote status` | Says what is there and changes nothing. |
| `cockpit-remote rotate [--force] [--dry-run]` | Replaces the Concierge with a fresh session, shows its progress, then attaches. `--force` rotates while round work runs inside the session, which dies; `--dry-run` writes the handoff and prints what would be done. |

**On the laptop** there is `cockpit-spira`, one `sh` script. To install it, run this with the worker's ssh
name in place of `WORKER`:

```sh
w=WORKER; ssh "$w" 'cat "$(dirname "$(readlink -f ~/.local/bin/cockpit-remote)")/../cockpit/remote/cockpit-spira-install"' | sh -s -- "$w"
```

It copies `cockpit-spira` from the worker's active release to `~/.local/bin/cockpit-spira` (put that directory
on your `PATH`), records the worker in `~/.config/cockpit-spira/worker` and prints both. Run it again to update
the copy or to change the worker. `COCKPIT_HOST`, when set, names the worker instead of the recorded one.

| Laptop command | Does |
|---|---|
| `cockpit-spira` or `cockpit-spira attach` | `cockpit-remote attach` on the worker. |
| `cockpit-spira status` | `cockpit-remote status` on the worker. |
| `cockpit-spira rotate [--force] [--dry-run]` | `cockpit-remote rotate` on the worker, with the same flags. |

## Filing work

Work enters through the filing contract, applied by `bead` (reached as `bead.sh`).

**To file a work bead:**

```
bead.sh file "<title>" --for <persona> --repo <name> [--priority N] [--body-file F] \
    [--depends-on <id>]... \
    [--issue github:<owner>/<repo>#<n> | --no-issue] [--express]
```

`--for` chooses the persona, and the lane labels come from that persona's rune; they are never set by hand.
The command writes the content and a lifecycle row, which is born `OPEN` and promoted to `READY` once the
bead's dependency edges are written, and prints the id. Refusals name their fix:
`bead: repo:<r> is not in the repo map`, `bead: repo:<r> does not admit lane <l>`, an identity guard when
the text names another repository. If the content was written and the row was not, the message ends with the repair,
`spira-lc create-bead <id> --ready`.

`--issue` files the bead with that GitHub reference, for any persona. A `--for skuld` filing also carries the
issue's text into the body (fenced when its author is not trusted), and states its issue:
`--issue` or `--no-issue`; otherwise it is refused
(exit 2) and nothing is created. While a request filed this way is still Skuld's, its settling says nothing on
the issue; once it has its cover sheet it is an ordinary item, and landing it comments on the issue and closes it.

A filing `--for builder` enters through Skuld's queue and gets its cover sheet first: what was expected, what
"done" means, limits, what it waits for and a priority, added to the same item above the request, which is never
rewritten. Skuld can instead ask a question or retire the request. Nothing added after a ready sheet sends the
item back to Skuld: the next builder reads it.

Three more flags shape a work bead. `--parent <id>` files it under a parent bead. `--stack-after <id>` says it
builds on another bead's unlanded work. `--target "<metric> <op> <value>"` writes a `Target:` line into the
body; such a bead can only be submitted with a verdict on the target (`work submit --met`,
`--contradicted` or `--short`). `--json` prints the result as JSON.

**To file a non-work bead** (a question, incident or proposal): `bead.sh file "<title>" --kind <kind>`.

**To change or retire a bead:** `bead.sh amend <id> [--note ...] [--priority N] [--append-body F]` changes
one nobody is working, and `--body-file F --replace` replaces its body; `bead.sh amend <id> --live --note
...` sends the change to the dwarf working it, which must answer before it can continue.
`bead.sh label add|remove <id> <label>` edits labels and `bead.sh dep add|remove <id> <depends-on-id>`
edits dependency edges. `bead.sh external-ref <id> --set github:<owner>/<repo>#<n> --why "<why>"` gives,
corrects or (`--clear`) removes the GitHub issue a bead is built for, recording who changed it and why as a
note; the issue's closeout follows the new reference, including for a bead that has already settled. `bead.sh drop <id> --reason <text>` retires one. `bead.sh lint --all` checks beads
against the contract and `bead.sh contract` prints it, with the personas, repositories and kinds it admits.

## Answering asks

An ask is a question the harness is waiting on you for. It is a bead, it arrives as mail in the operator's
mailbox, it appears in the ops pane's `decide` section, and it places an ask hold on the work bead it
concerns. Every ask states a default.

**To see open asks:** `mail list operator --unread`, or `spira-lc list-asks`. `mail read operator` prints
the oldest unread message and marks it seen, `mail count operator` prints how many are unread, and
`spira-lc show-ask <id>` prints one ask's record.

**To answer by mail:** reply from the mail client. The reply is submitted over SMTP to the scheduler,
delivered to the asker's mailbox, and the scheduler's mail task then notes the answer on the ask and the
work bead, closes the ask and lifts the hold. The closing is published on `ask/<id>` and the bead's new
state on `bead/<id>/state`, which is how a waiting session learns of it.

**To relay an answer given in conversation:** `reply <bead-id> "<text>"`. It comments on the bead, sends
the threaded mail answer, lifts the hold and tells a live dwarf on the bead. `--default "<new default>"`
revises the ask's default instead, and is refused when the bead has no open ask. If the hold could not be
lifted it prints `reply: ask hold on <id> not lifted` and names the repair,
`spira-lc reply <id> answer-<id> <actor>`.

**To ask something back:** use "Ask back" on the question's page. The question stays open and the item stays
held. The message goes to whoever asked, or to the Concierge when that session has ended. The reply appears
on the same page; until then the page, `/waiting` and the ops pane say "you asked something back". A mail
reply from you to the question is still your answer.

**To close an ask that no longer applies:** `resolve <ask-id> "<reason with evidence>"`. It closes the ask
and withdraws its hold. It refuses a work bead (`resolve closes an ask bead. To lift an ask hold on a work
bead use reply`).

The scheduler also withdraws an ask once its work item is landed, superseded or dropped, and closes one
whose verification command passes. An ask that stops applying for any other reason waits for you.

## Stopping, draining and resuming

| To | Command | Effect |
|---|---|---|
| Stop everything now | `world stop --why "<text>"` | Writes `<run>/world.halted`, halts the scheduler, stops the work units and slays each live dwarf. The scheduler keeps running, halted, so it can report. `--round-drain` lets a round in flight finish. |
| Start again | `world start` | Removes the stamp and resumes the scheduler; effects held by the halt run in the order they were requested. Starts the timers and the services of the work and observability planes, the metrics stack among them, and names any that is not active. |
| Let running work finish | `world drain [--until T] [--owner O] [--timeout SECS]` | Stops new work and waits for live dwarves. On timeout it prints `NOT DRAINED`, exits 1 and leaves the stamp. `--reboot` marks the drain as preceding a reboot. |
| End a drain | `world resume` | Lifts the drain. `cockpit.sh resume` does this after a planned reboot. |
| Stop some lanes of one repository | `world pause --repo R [--lanes L] --reason T --until T` | Undo with `world unpause`. |
| Keep named beads from being claimed | `world pause --reserve <beads>` | Undo with `world unpause`. |
| Hold every item that arrives | `world hold-incoming --why T [--review-by ISO] [--owner O]` | Each item born or promoted from then on carries a manual hold; rounds and running work carry on. Let one through with `spira-lc unhold <id> manual`. |
| Stop holding arrivals | `world release-incoming` | Turns that off and lifts the holds it placed that still stand; prints each id lifted or left. |
| Hold one repository's rounds | `batcher pause-set --repo R --by operator --reason T` | `pause-lift` resumes, `pause-show` prints. A `--by` other than `concierge` or `operator` is refused. |
| Cut again a round that ended without landing | `batcher recut --repo R --batch ID --by operator --reason "<what changed>"` | One cut of that round's members and no others, or a refusal saying why. For an unjudged round, `ID` is the latest one the batcher's no-cut reason names. |
| Suspend one unit or condition | `ctrl suspend <subject> --reason <text> --owner <bead> [--until YYYY-MM-DD]` | Repair tasks leave the subject alone. `ctrl resume <subject>` ends it; `ctrl list` prints all; `ctrl divergence` shows where the record and the units disagree. |
| Change the dwarf limits | `dwarves set <n>`, `dwarves unset`, `dwarves pool <n>` | Sets the fleet ceiling (`spira.max_live_dwarves`) or the task pool (`spira.max_dwarves`). |
| Pause for an account outage | `capacity.sh pause <seconds>`, `capacity.sh resume` | `capacity.sh status` says whether a pause is in force. |

`world stop` exits 1 with `stop INCOMPLETE` when the scheduler did not acknowledge the halt, or names a unit
that would not stop; repeat the verb once the cause is gone.

`world stop` and `world start` act on planes, the groups each unit declares itself in: `--work` (the
default for a stop), `--observability`, `--maintenance` or `--all`. `world stop --grace <seconds>` bounds
the wait for units to stop and `--round-drain-timeout <seconds>` the wait for a round in flight.
`world drain --deadline <seconds>` slays the dwarves still live at the end, where `--timeout` leaves them
and reports. `world status` lists the units a stop never stops. Every stop, drain, start, resume and
pause is recorded as a typed row with a cause from a closed set (`operator`, `incident`, `deploy`,
`reboot`, `drain`, `landing`); `--cause <word>` on `world stop` and `world pause` chooses it.

**To stop a landing pass that is running:** `landing-pass halt [--reason <text> | --reason-file <file>]
[--dry-run]`.

**To stop one dwarf:** `dwarf stop <bead> [--why <text>]` asks the live dwarf to stop at its next heartbeat.
`slay --bead <id> [--why T] [--keep-work] [--close REASON | --reopen]` stops it now: it kills the session,
saves the worktree and leaves the bead consistent. Exit 0 means the dwarf is stopped and the bead is
consistent, 1 that a step could not be done (the output names it), 2 a usage error or unknown bead.

**To put a dwarf on one bead regardless of the pool:**
`dwarf direct <rune> <bead> --by <who> --reason <why>`.

## Changing configuration while the harness runs

`spira-config set` and `unset` tell the running scheduler which key changed and print what it did with it.

| Printed | Meaning |
|---|---|
| `scheduler re-pinned <key>` | The scheduler holds the new value. |
| `in force: the scheduler holds <value> for <key>` | The value did not change. |
| `written; the scheduler still holds <old> for <key> and takes <new> at its next safe point (<what it waits for>)` | The file is changed. The scheduler takes a key between turns, and not while a round is being driven on it or a task that reads it has an effect in flight; each waiting key is taken at its own safe point. |
| `written; the scheduler reads <key> only when it starts and holds <old>; restart it to take <new>` | A key the service itself reads at start, such as the task modes. |
| `written; the scheduler ... did not answer within <n>s ... and still holds its old <key>` | The new value is not in force; `set` exits non-zero. Run the same `set` again. |
| `written; the scheduler is not running ...; it reads <key> when it starts` | Nothing more to do. |

`spira-config get --running <key>` prints the value the scheduler holds.

**To pause one task:** every task has a mode, `act` or `observe`, which its `task.toml` declares. Override
one task by name and restart the scheduler:

```
spira-config set spira.task_mode_overrides "<task>=observe" <file>
systemctl --user restart spira-runtime-<instance>.service
```

The task keeps observing, and each effect it would have run is recorded as shadowed and does not run.
Setting the override to empty and restarting resumes it. A name no task declares is refused by the restart and by `spira-runtime check-config`, which prints every task with its effective mode. `world scheduler-status` shows each task's mode. To
pause all of them, use `world stop`.

## Holds

A hold keeps a bead from being claimed or moved without changing its state. There are four kinds.

| Kind | Placed by | Lifted by |
|---|---|---|
| `ask` | A question about the bead: `work blocked`, or mail of kind `question` naming the bead. | An answer (`reply`, or a mail reply) or the ask's withdrawal (`resolve`). `unhold` never lifts it. |
| `poison` | The dwarf's teardown, when charged attempts on the bead reach the threshold (three unless set otherwise). | `spira-claim unpoison --bead <id> --cause <text>`, which lifts it and verifies the result. Diagnose first; `--dry-run` shows what it would do. |
| `wait` | A timed snooze: `spira-lc hold <id> wait "snooze-until:<epoch seconds>"`; the harness's own waits on other work. | The reconciler's hold sweep, once the recorded time has passed; `spira-lc unhold <id> wait`. |
| `manual` | A person: `spira-lc hold <id> manual --purpose <sequence\|verify> --reason <text> [--review-by <date>]`. A manual hold must state its purpose: `sequence` waits for other work, `verify` vouches for the tip. | `spira-lc unhold <id> manual`. |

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
`PassRunning`, except `queue round eject --red --suites <csv>` by `concierge` or `operator`, which records the red,
stops the pass and lets the remaining members start a new one.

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
<condition>` and `queue round start --by <owner> --reason <text>`. While a stop stands no round is cut; an
open round is not touched, and a landing does not lift the stop. Only `round start` ends it, and
`round status` shows it.

**To work a forge-queued repository:** `queue step <repo>` (or `--all`) settles its open batch, which the
scheduler also does on its own; `queue verdict <repo>` judges it once; `queue batch show --repo <repo>`
prints the batch record; `queue eject <id>` and `queue abandon [<repo>] --reason <text>` remove a member or
give the batch up, each with `--dry-run`.

**To move a repository between the two queued modes:** `queue mode-switch <repo> <queue.forge|queue.local>`.
It settles whatever forge batch the repository has and then flips the mode, and it stops when that batch
cannot be settled yet or anything is still in delivery.

**To undo a local landing:** `queue rollback-local [<repo>]` takes the previous archived round head
(`refs/archive/rounds/<n>`) of a `queue.local` repository, verifies and activates the release that already
exists for that commit, and then resets the landing ref to it. It refuses when no release is in force or
none exists for that commit, and changes nothing if the activation fails.

### Break-glass paths

Each path below goes around a judgement the loop normally makes, so each demands the evidence that
replaces it and records who acted.

| Path | Command | Evidence demanded |
|---|---|---|
| Land one bead by hand | `queue hand-land <id> --tip <40-hex> --by <actor> --reason <why> --evidence <checks> --evidence-tip <tip> --round <wait\|subvert>` | The checks run, on exactly the tip being landed. `--round` must say whether the landing waits for the open round or voids it. `--dry-run` shows the plan. |
| Revert a landed bead | `queue revert <id> --by <batcher\|concierge\|operator> --reason <evidence> --round <wait\|subvert> [--tip <40-hex>]` | The evidence the landing is unfit. Lands the revert, activates its release (rolled back on a fault), and sends the bead to REWORK on `spira/<id>`, re-applied on top of the revert. `--tip` hands in a revert built by hand; `--dry-run` shows the plan. |
| Absolve an ejected red tip | `queue absolve ...` (above) | The checks run and the tip they ran on. |
| Lift a verification hold on an ejected red tip | `spira-lc unhold <id> manual --reason ... --evidence ... --evidence-tip ...` | The same three. |
| Record a mend made by a person | `queue round mended <batch> <failure> --tips <id:tip,...> --checked <crate:x\|suite:y,...> --by <concierge\|operator> --evidence <checks> --evidence-tip <tip>` | What was re-run and on which tip. |
| Mark a bead landed from git proof | `queue settle-landed <id> --by <actor> --evidence-tip <sha>` | The commit on the landing ref. |
| Take the queue for yourself | `queue claim --reason <text> [--force]`, then `queue release` | A reason; the claim is recorded. |
| Run an unlanded commit | `release activate <sha> --hotfix "<reason>"` | A reason; the hotfix stands until landed or rolled back. |

## Releases

A Home repository whose runtime is managed apart (its provider code has its own artifact) sets `spira.home_repo_ships_release` to `false`: no landing or refresh then builds, verifies or activates a release, `skew`, `watch.skew`, the factory page and main-health judge no Home landing against the runtime, an `item-live` duty is due when its item is `LANDED`, and the install preflight does not measure release currency. The runtime then changes only by `release import <tarball>`, `release verify <sha>` and `release activate <sha>`; `deploy.sh` is not that path.

**To see what is running:** `release status [--json]` prints the current and previous release, and
`RUNNING UNLANDED <sha>: <reason>` while a hotfix stands.

**To activate:** `release build <commit>`, `release verify <sha>`, `release activate <sha>`. A failed
activation undoes itself and prints `activating <sha> failed, rolled back to <prev>`; anything it could not
restore is listed under `UNDO INCOMPLETE`. An activation or rollback that changes the saga version first
drains the world, and refuses when running sessions do not finish.

**To roll back:** `release rollback`. Units that did not come up afterwards are each named with the
`systemctl --user start <unit>` that starts them.

**To check for skew:**

| Command | Finding | Exit |
|---|---|---|
| `skew check` | `NOT-LATEST`: a newer release exists. `MANIFEST-MISMATCH`: the tag and the release disagree. | 0 none, 1 a finding, 3 could not check |
| `units-install --diff` | Installed unit files differ from what the release renders. | the same |
| `skew refresh [repo]` | Brings a checkout, or the running release, up to its landing ref. | 0 done, 1 declined or failed, 3 could not check |

Exit 3 is never "no finding". See [install](install.md) for upgrades and hotfixes.

Landing a change does not deploy it; only an activation changes what runs. `release build` accepts
`--repo R` and `--target-dir T` or `--bin-dir D` (use programs already built), `release verify` accepts
`--no-pre-activate`, and `release activate` and `rollback` accept `--settle SECS`,
the bound on waiting for restarted units to settle.

## Alarms and incidents

A detector that finds something tells you in one of four ways: an alarm (a retained value on the topic
`alarm/<key>` that stands while the condition is true), an incident bead (a work item, one per
reference), a condition record in the control store, or mail.

**To see what stands:** `incident list` prints open incidents and unfiled intake rows.
`spira-lc condition list --owner <watcher>` prints a watcher's standing conditions. `<run>/watchtower.log` carries one line for each host sweep
that was not nominal. `watchd status` prints one row per watched log with its unread count, and
`watchd peek [name]` prints the unread lines without marking them read.

**To clear or quiet one:** an alarm clears itself when its condition ends. `incident alarm --clear
<reference>` clears one by hand. `spira-lc condition ack` and `condition silence` (each with `--owner`) acknowledge or silence a
condition without closing it. `incident retry [<reference>]` makes unfiled incidents eligible to file now,
and `incident collapse <dup> --of <keep>` marks a duplicate.

What the common findings mean:

| Finding | Raised by | Meaning | First thing to read |
|---|---|---|---|
| `incident:failed-unit-<unit>` | watchtower | A unit is in the failed state. | The unit's log under `<run>` |
| `pressure` | watchtower | A standing host condition. | `<run>/watchtower.log` |
| `STRANDED <kind> <id>` (mail) | strand | Ready work has not moved past its grace period. | `strand report` |
| An incident filed by a reconciler row | reconciler | A row's step did not close its gap, or it declares none and the gap stood past grace. | `<run>/reconciler.log` |

Some detectors only observe as shipped: kinds listed in `spira.reconciler_shadow_kinds` are logged and not
acted on. A task set to `observe` in `spira.task_mode_overrides` records what it would have done. The owner of each
condition is tabulated in [detection and repair](components/detection-and-repair.md).

### The lifecycle sections

The lifecycle section is published by a scheduler task (`lifecycle.section`). A halt holds its effects while it keeps observing.

| To | Command |
|---|---|
| Read one section, or all with their ages | `spira-lc section get <Kind>/<name>`, `spira-lc section list [--kind K]` |

## Subscriptions

`spira-sub` delivers changes on bus topics into the Concierge's session as lines of the form
`[sub:<id>] <topic> k=v ...`. Every verb takes `--as <name>` and defaults to `concierge`.

| To | Command |
|---|---|
| See the set, the broker's state and whether the session is reading | `spira-sub list` |
| Subscribe to a topic filter | `spira-sub add <filter> [--note <text>] [--once \| --batch <interval>]` |
| Record a promise with a deadline | `duty add --text "<what>" --by <RFC 3339 instant> [--when <condition>]` |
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
`rule.sh retire` takes `--merged-into <slug>` in place of `--replaced-by`, not both. `rule.sh audit` checks
that the tools every statute names, and the tools, skills and paths every persona prompt names, exist
in the release. The generated book
is the directory `spira.law_book` in the checkout `spira.wiki` names. `sop list --retired` lists retired
runbooks and `sop write <slug> --revive <file>` brings one back.

## Backups and restore

There are two stores. The control store (lifecycle rows, rounds, asks, the audit log) is one SQLite file
served by `spira-lc`. The planning store (bead content, statutes, runbooks) is a Dolt SQL server.

**Control store.** The server ships it continuously to the destination in `spira.lc_backup_url`: a
snapshot on a schedule and one run of commits per shipping tick between snapshots.
`spira-lc ship-status` prints the served store's head as JSON; the serving process adds the oldest revision
not yet shipped and since when it has waited. `spira-lc admin-drill --scratch <dir>`
restores the newest local snapshot into scratch space, replays the runs and proves the result equals an
independent fold of the audited writes.
`world store-maintenance --owner <who> --why <text> -- <command>` stops the store, runs a command and
starts it again.

**Planning store.** `lc-backup.sh run` uploads each database's new table files and a manifest (the unit
`lc-backup.timer` runs it every five minutes). `lc-backup.sh age` exits 0 while every database's newest good
backup is within `spira.lc_backup_max_age`. `lc-backup.sh drill` runs once a week
(`lc-backup-drill.timer`). It restores both stores with the two restore commands below, over the local
copies laid out as the destination is, then compares each database's row counts with the live store's.
Both reach a live database only through its running server: with the server down a run fails and a drill
defers.

`run` and `drill` end by pushing each store's last good backup and last passed drill (`0` for none) to
the metrics store, where Grafana pages when either is stale or has never been told.

Apart from the backup's timer, the scheduler reads the stamps those runs leave and mails the operator when a
store is stale or has none, halted or not. `world start` enables and starts the timers, and `doctor` fails on
one that is off. Nothing reports this while the whole machine is down.

The scheduler uploads what the control store's server stages, and a halt holds that too. On a halted
installation, `spira-lc admin-ship-drain` uploads what is staged; run it and `lc-backup.sh run`, with
the upload credential in the environment, before another machine takes over.

### Reservations, stops and halts

`lc-serve` copies what is reserved or stopped under `<run>` into the control store, so it leaves the machine
with it: reservations, repository stops (`world pause`, and a `hold:` round pause), halt stamps and a drain.
The marker of a planned reboot and round pauses that lift themselves stay behind.

`admin-restore` prints what the restored store carries. The first `lc-serve` to open that store puts it back
under its own `<run>` before it answers anyone, and logs each one as `restore:`. It never lifts or overwrites
what is already set there, and a drill, which restores into scratch space, puts nothing back. A halt is lifted
by `world start`; reservations and stops stay until `world unpause` or `batcher pause-lift`.

#### When the stops cannot be read

A damaged record, or a backup made before backups carried them, halts the work plane. `world status` says
`NOT STARTABLE` and why, and `world start` and `cutover-mode` refuse. Whatever could be read is in place. Set
the rest by hand with `world pause`, from the old machine or your own notes, then:

```
world start --without-restored-stops "<why>"
```

Your reason is recorded in `landing.log`.

The upload credential can only add objects. Nothing in the harness reads, lists or deletes the
destination, so you download a backup under your own identity, then restore the local copy. A `file://`
destination needs only a copy.

### Restoring the control store from its off-box backup

In a `spira.lc_backup_url` of `s3://<bucket>/<prefix>/`, the control store's objects put their kind ahead of
the prefix. In a `file://<dir>/` destination they are `<dir>/<kind>/...`.

| Object | What it is | Expires after |
|---|---|---|
| `hourly/<prefix>/snapshot/<rev>` | every snapshot (a whole store) | 7 days |
| `hourly-chain/<prefix>/sum/<rev>` | that snapshot's SHA-256 | 8 days |
| `hourly-chain/<prefix>/revlog/<from>-<to>` | the commits between snapshots | 8 days |
| `daily/<prefix>/snapshot/<rev>` | the first snapshot of each UTC day | 90 days |
| `daily-chain/<prefix>/sum/<rev>` | its SHA-256 | 91 days |
| `latest/<prefix>/snapshot` | a copy of the newest daily one, its SHA-256 in its first line | never |

The bucket's lifecycle rule does the expiring (`tools/backup-retention/`, applied by the bucket's owner);
nothing in the harness deletes. A version that expired or was replaced is kept 7 more days. `latest` is the
one object ever overwritten, once a day, so it can be up to a day older than the newest hourly snapshot,
and it stays when uploads stop. A store that commits nothing takes no new snapshot, so a quiet day has no
daily one. A snapshot uploaded before the kinds came first in the key, under `<prefix>/snapshot/`, expires
after 90 days, and its sum and runs after 91. `<db>/files/`, `<db>/manifests/`, `archive/` and the lease
never expire.

1. Download into an empty directory. Take one of these.

The newest state, or any hourly snapshot of the last 7 days:

```
aws s3 sync s3://<bucket>/hourly/<prefix>/ offbox/ --profile <your profile>
aws s3 sync s3://<bucket>/hourly-chain/<prefix>/ offbox/ --profile <your profile>
```

One day's snapshot, up to 90 days back. Take it and its sum alone: the runs between it and newer ones have
expired, so a restore refuses them as a gap. `aws s3 ls s3://<bucket>/daily/<prefix>/snapshot/` dates each.

```
aws s3 cp s3://<bucket>/daily/<prefix>/snapshot/<rev> offbox/snapshot/<rev> --profile <your profile>
aws s3 cp s3://<bucket>/daily-chain/<prefix>/sum/<rev> offbox/sum/<rev> --profile <your profile>
```

The latest snapshot, when the others have expired:

```
aws s3 cp s3://<bucket>/latest/<prefix>/snapshot offbox/latest --profile <your profile>
```

A backup made before the kinds came first in the key:

```
aws s3 sync s3://<bucket>/<prefix>/ offbox/ --profile <your profile> \
  --exclude '*' --include 'snapshot/*' --include 'sum/*' --include 'revlog/*'
```

2. Build a store from the download:

```
spira-lc admin-restore --from offbox --out <path>
spira-lc admin-restore --latest offbox/latest --out <path>     # for the latest snapshot
```

`--from` takes the newest snapshot downloaded, checks it against its sum, replays every run after it and
prints the snapshot file it chose. `--latest` checks the object against its first line and replays nothing.
Both refuse, naming what is wrong, a snapshot whose sum is missing or differs and an `--out` that exists,
and `--from` a gap between runs; a refusal leaves no `--out`. Neither falls back to an older snapshot. A run
missing after the newest one downloaded cannot be detected, so compare the revision it says it replayed
through with what you expect.

A restored store is marked: nothing of a repository with a live item is claimed, put in a round or published
until `spira-lc admin-restore check --apply` (`world start` runs it) has looked up its items' commits. An item
whose commit is missing, and every item built on it, starts again; `admin-restore check` alone only reports.

3. Put it in place. Choose a `spira.lc_backup_url` prefix that has never been used: the restored store's
revisions repeat ones already shipped. `STORE` is `spira.lc_store_path`, `SHIP` is `spira.lc_ship_dir`
(`<run>/lc-ship` while that is empty), `NEW` is the `<path>` you restored to, `CONFIG` is the config
file to write and `RUNTIME` is `spira-runtime-<instance>.service`. `store-maintenance` holds `lc-serve`
stopped while the commands run and starts it when they end. It leaves the scheduler running, and the
scheduler's upload task keeps the URL and ship directory it started with, so the last command restarts
it: otherwise it would upload the restored store over the old backup. The old store's `-wal`, `-shm`, outbox and day files move aside with it: the restored store must
find none of them.

```
world store-maintenance --owner "$USER" --why "control store restore" -- \
  env STORE="$STORE" SHIP="$SHIP" NEW="$NEW" CONFIG="$CONFIG" RUNTIME="$RUNTIME" URL="s3://<bucket>/<new prefix>/" sh -ec '
ASIDE="$STORE.before-restore"; mkdir "$ASIDE"
for f in "$STORE" "$STORE-wal" "$STORE-shm" "$STORE.outbox" "${STORE%.db}".events-*.db* "${STORE%.db}".receipts-*.db*; do
  if [ -e "$f" ]; then mv "$f" "$ASIDE"/; fi
done
if [ -e "$SHIP" ]; then mv "$SHIP" "$SHIP.before-restore"; fi
mv "$NEW" "$STORE"
spira-config set spira.lc_backup_url "$URL" "$CONFIG"
systemctl --user restart "$RUNTIME"
'
```

4. The control store can now be seconds old and the planning store hours old, and the repair sweeps refuse
until both agree:
   1. Restore the planning store from its newest backup, at its stamped planning watermark (below).
   2. Reconcile: file again in the planning store the writes that backup lacks, those between the two
      stores' watermarks.
   3. Lift the guard: stamp both stores to one planning watermark, or raise `spira.plane_skew_max` past
      the measured skew for one pass of `reconcile-content`, `drop-orphans` and the rowless repair, then
      put it back.

### Restoring a planning-store database from its off-box backup

The destination holds, per database, `<db>/files/<name>` (table files named by their content, each uploaded
once and never rewritten) and `<db>/manifests/<UTC stamp>-<head commit>` (one per run).

1. Download one database's backup:

```
aws s3 sync s3://<bucket>/<prefix>/<db>/ offbox/<db>/ --profile <your profile>
```

2. Restore it into a directory that does not hold that database:

```
lc-backup.sh restore --from offbox --db <db> --into <dir>
```

It takes the newest manifest (keys sort by stamp, and the part after the `-` is the commit the restore
reaches), restores the files it names as `<dir>/<db>`, and requires that commit in the restored history.
It refuses a file the manifest names and the download lacks, naming it, and a `<dir>` that already holds
`<db>`. A failed restore leaves no `<dir>/<db>`.

3. Put it in place with the database server stopped. `dolt-beads.service` refuses a manual stop; the
comment in the unit says how to allow one. Move the old `<db>` out of the data directory
(`spira.dolt_data`), move `<dir>/<db>` into it, restore that refusal and start the server. With
the server up again, move `<run>/statutes` and `<run>/memories-cache.json` aside: they are copies of the old
store that readers ask first, and each is made again from the new one. With
`spira.dolt_durable` set, the start keeps a database already in the data directory, and `store-persist`
copies it to the durable directory on a later pass.

The restored planning store is as old as the manifest's stamp, while the control store may be newer.

Retention at the destination must never expire `<db>/files/` or `archive/`: a table file is uploaded once
and every later manifest may still name it, and the newest `archive/test-registry-*` object is the only
off-box copy of the test registry.

When the data directory is RAM-backed (`spira.dolt_durable` is set), `store-persist` also keeps a copy on
local disk: `store-persist age` prints how old the newest finished pass is and exits 1 past its bound, and
the database unit runs `store-persist restore` before each start.

**Test registry.** `test-registry backup --out <file>` writes a consistent copy of the registry file; a
restore is that file copied back. `lc-backup.sh run` also uploads such a copy to
`archive/test-registry-<UTC stamp>.sqlite`, and `lc-backup.sh age` reports its age beside the databases'.
To restore from there, stop every writer of the registry, copy the newest object over the file
`spira.test_registry_path` names, remove any `-wal` and `-shm` files beside it, and start the writers.

No destination, an unreadable stamp and an age past the limit are all reported as failures, never skipped.

### What travels with a move

`lc-backup.sh run` ends with `spira-move ship`, which uploads five things when they change: the settings, the
project list (each repository's row, remotes without any password, and the commit its landing ref was at), the
review records (`<run>/cr`), the mail (`spira.mail`) and the Concierge's current conversation. A file is stored
once as `carried/files/<sha256>` and each change adds a `carried/manifests/<time>-<digest>`, so nothing is
overwritten and no expiry rule covers them.

Left out, and named for a person to supply: a setting whose value is a credential, the files that settings ending
`_file` or `_key` name, and a review record that holds a key or a token. Mail and the conversation go as they are.
Items' branches, the wiki and sign-ins do not travel.

`spira-move arrive` brings these to another machine, or back to one that ran `spira-move handover`: see the [failover runbook](runbooks/failover.md).

## The active-installation lease

With `spira.lease_url` set, one object in S3 says which installation is active. `lc-serve` extends it every
minute while this installation holds it. Empty, the default, means there is no lease.

An installation that does not hold the lease changes no work and nothing outside itself:

- **Work.** `lc-serve` refuses claims, submissions, rounds, landings and item edits. A holder cut off from S3
  goes on for 8 minutes after its last extension was sent.
- **Outside.** Pushes, GitHub writes, wiki pushes, Margin comments and collections each ask S3 first, so they
  are refused from the first request S3 does not answer. With `lc-serve` down they are refused.
- **The scheduler** holds its work effects, and runs them when the lease is back. This is not a halt: it
  neither sets nor clears one.
- **Still written:** journals, alerts, backups, session ends, restore and provisioning. Live sessions keep
  running and cannot submit.

When the lease returns, every claim in progress gets its full length again and nothing is reclaimed for 2
minutes. While an installation that is not halted lacks the lease, the Grafana alarm `spira-lease-lacking`
says why. Refusals are in
`lease.log` in the run directory. `world start` takes the lease before it lifts any halt, counting down while
another installation's is still live; Ctrl-C leaves the world as it was. Nothing takes over by itself, and
after a reboot the lease is not held until `world start` or `lease acquire`.

- `spira.lease_url` is `s3://<bucket>/<key>`, naming the one object the lease's key was made for:
  `lease/<instance>.json` in the backup bucket, for example `s3://<bucket>/lease/prod.json`. `<instance>` names
  the Spira, not a machine: every machine it can be handed to sets the same address. The object is outside the
  backups' prefixes, and no lifecycle rule may expire it.
- `spira.lease_key_file` is a file of `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_DEFAULT_REGION`
  lines, mode 0600. It is not the backup's upload key. It needs `s3:GetObject` and `s3:PutObject` on that one
  object, and nothing else. Without `s3:ListBucket`, S3 answers 403 for a missing object as for a bad key.
- Restart `lc-serve` and `spira-runtime` after changing either.

The first time, and whenever the object is missing or damaged, `spira-lc lease acquire --force --why <why>`
creates it. `lease show` says who holds it and `lease check` asks S3 whether this installation still does.
To hand over: `world stop --all`, `lc-backup.sh run`, `spira-lc admin-ship-drain`, `spira-lc lease release`,
which refuses until both backups are complete and waits out any outside change still running (at most 70
seconds); then `world start` on the other machine. A lease nobody released can be taken 10 minutes after its
last extension.

## Files to read first

| File under `<run>` | Written by | Read it when |
|---|---|---|
| `spira-runtime.log` | the scheduler | A task is not running, or the scheduler restarts. |
| `world.halted`, `world.draining` | `world` | Nothing is being claimed; the text says when and why. |
| `dwarf-ledger.log` | `dwarf` | You need what each session did and how it ended. |
| `<bead>.saga` | `dwarf` | One bead's sessions misbehave: what each did. `dwarf transcript --bead <id>` prints it. |
| `<bead>.log` | `dwarf` | You need the tool's own raw output. |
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
