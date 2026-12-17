# Architecture

This document describes the harness as it runs on one machine: which processes stay up, where state is
kept, how one work item travels from filing to running code, what flows between the parts, what is on
disk, and what happens when something stops. It assumes the vocabulary of [concepts](concepts.md); every
term is also in the [glossary](glossary.md).

Placeholders used below: `<run>` is the harness's run directory, `<releases>` the directory of releases,
`<release>` the release in force, `<repo>` a registered repository's checkout, `<mail>` the mail root.

## The shape in one picture

```
 operator ── cockpit panes, mail client, web view (loom)
    │                                   ▲ snapshot files, maildirs, HTTP
    ▼                                   │
 Concierge session ◄── spira-sub ◄── message broker (topics) ◄── publishers
                                        ▲
 ┌──────────────────────────────────────┴───────────────────────────────────┐
 │ scheduler (spira-runtime serve): tasks, effects, sources, control socket │
 └───┬───────────────────────┬───────────────────────────┬──────────────────┘
     │ journal, reads, writes│ starts transient units    │ git, forge, mail, metrics
     ▼                       ▼                           ▼
 spira-lc serve          dwarves, gates, round passes,   repositories, the forge,
   ├─ control store      landing pass, persona sessions  maildirs, metrics and log stores
   └─ planning store (Dolt SQL server)
```

One process, the scheduler, decides when anything happens. One process, `spira-lc serve`, decides what
state anything is in. Everything that does heavy work (an agent session, a gate, a test pass) is a
transient unit that the scheduler starts and that ends when its work does.

## Processes

Units are rendered from templates at install time and carry the installation's instance name. The full
table of templates is in [systemd/README.md](../systemd/README.md); the installer's choice of which a
machine gets is in [install/README.md](../install/README.md).

### Long-lived

| Process | Unit | What it does |
|---|---|---|
| Scheduler | `spira-runtime.service` | `spira-runtime serve`. Hosts every task of the loop, runs their effects, listens to sources, and answers the control socket. Sends watchdog pings to the service manager; 30 seconds without one restarts it. |
| Store server | `lc-serve.service`, or `spira-lc.service` when it runs as its own system user | `spira-lc serve`. The only process that opens the control store, the only writer of lifecycle, and the door through which bead content is read and written. Serves a Unix socket. |
| Planning store | `dolt-beads.service` | A Dolt SQL server over the bead content. Before start and after stop it runs `store-persist` to restore from and save to the durable copy. |
| Planning store persistence | `dolt-persist.service` | `store-persist run`. Copies a RAM-backed planning store to disk on an interval. Installed only when a durable copy is configured. |
| Message broker | `spira-broker.service` | `mosquitto` on a Unix socket, no TCP. Keeps retained values across a restart. Every activation restarts it. |
| Subscribers | `spira-sub@<name>.service` | `spira-sub run`, one per subscribing session. Holds the session's topic filters and delivers news into it. |
| Web view | `spira-loom.service` | `loom`. Read-only HTTP pages over the stores and the cockpit's snapshot files. |
| Compiler cache | `sccache-dav.service` | `sccache-dav`. The cache store shared by round builds. Installed only when its address is configured. |
| Observability stack | `spira-metrics-vm`, `-logs`, `-collector`, `-grafana` | Four containers: the metrics store, the log store, the telemetry collector and the dashboards. |
| Unit-run recorder | `spira-unit-run-dbus.service` | `unit-run watch`. Records one row per execution of a user unit and publishes how each ended. |
| Process-start counter | `spira-proc-starts.service` (system unit) | `proc-starts`. Counts process starts in the kernel and pushes them as metrics. |

### On a timer

Only three timers exist outside the scheduler. Everything else periodic is a scheduler task.

| Timer | Fires | What runs |
|---|---|---|
| `spira-watchdog.timer` | every minute by default | `spira-watchdog pass`, which restarts the scheduler when it is absent or wedged (see the failure model). |
| `lc-backup.timer` | twice a day | `lc-backup.sh run`, an off-box backup of the stores. |
| `lc-backup-drill.timer` | once a week | `lc-backup.sh drill`, which restores the newest backup into scratch space and checks it. |

### Transient, started by the scheduler

| What | Started by the task | Runs |
|---|---|---|
| A dwarf | `sentinel-call` | `dwarf <rune>`: claim, worktree, agent session, teardown. |
| The gated landing pass | the `landing-start` decider | `landing-pass land`, as the unit `spira-landing`. |
| A gate | `gate.worker` | `gate.sh <branch> <repo>`, which runs `gate`. |
| Round legs (assemble, certify, image build, corpus) | `batcher.local`, `batcher.forge` | `batcher-cut`, `queue`, `round-vm`. |
| A forge batch's judgement leg | `queue.step` | `queue verdict <repo>`. |
| Cockpit repair, Concierge start | `cockpit.ensure`, `concierge.ensure` | The oneshot units `cockpit-ensure.service` and `concierge.service`. |
| Planning store collection | the reconciler | `dolt-store-gc.service`, when the store's disk runs short. |

A round pass runs either on the host or in a virtual machine on a local hypervisor; `round-vm` decides and
keeps the pool of machines. The host is the default and runs one pass at a time: a pass waits for a busy
host slot, and the machine is used only when the host is switched off or lacks the pass's image. The Concierge is neither long-lived by unit nor transient by task: it is an
agent client in its own terminal-multiplexer server, started by `concierge.sh` and kept present by
`concierge.ensure`.

## The two stores

| | Control store | Planning store |
|---|---|---|
| Holds | One lifecycle row per bead; delivery, batch, ask and mending rows; gate verdicts and readiness; claim and round locks; the audit log of every transition; conditions, incidents and sections; the scheduler's journal; recorded work requests | Bead content: title, body, labels, priority, dependencies, notes; statute and runbook texts |
| Form | A revisioned key-value store in one SQLite file, written only by compare-and-set transactions | A Dolt SQL server |
| Opened by | `spira-lc serve` alone; a second opener is refused | The Dolt server; harness code reaches it only through `spira-lc`'s content door |
| Clients | `spira-store` (the socket client), `store-view` (an in-memory projection kept current by watch), the `spira-lc` program | The same client, through content verbs |
| Durability | `synchronous=NORMAL`; the head revision jumps on every open so no revision is issued twice; an off-box copy made of snapshots plus revision-log runs | `store-persist` copies to disk when the data directory is RAM-backed; the backup timer |

The fresh component documents often say "the lifecycle store" for the service `spira-lc serve` together
with the control store it owns. The two stores are kept in agreement by one rule: lifecycle is decided
only in the control store, and `spira-lc` alone writes each bead's status in the planning store, derived
from the row. A static analyser, `lifecycle-guard`, refuses code that reads or writes lifecycle any other
way.

Every write that is not telemetry leaves an audit event at its revision. A write carries a request id; a
repeat with the same id is answered with the first result and changes nothing. A caller gets exit 0
(applied), 1 (no row), 3 (refused, final) or 2 (cannot tell, state unknown).

Read more: [stores](components/stores.md), [lifecycle](components/lifecycle.md).

## The path of one bead

This follows a builder bead in a repository whose land mode is `queue.local`, which is how the harness
lands its own code. Scheduler tasks are named as in [runtime tasks](components/runtime-tasks.md).

| # | Step | Program | Scheduler task | Bead row |
|---|---|---|---|---|
| 1 | File | `bead file` writes the content and calls `spira-lc create-bead`, then `promote-filed` | none when a person or session files; `intake.*`, `trigger.*`, `incident.file` when the harness does | `OPEN`, then `READY` |
| 2 | Judge readiness | `spira-lc` publishes a readiness record per bead (may it be claimed now); `spira-claim` ranks the ready set of each rune | `readiness-dependents` has dependents judged again when a bead changes | `READY` |
| 3 | Call a dwarf | the planner in `sentinel` decides which runes to start | `sentinel-call` starts a transient unit `dwarf builder` | `READY` |
| 4 | Claim | `dwarf` takes the ready set and a stack proposal from `spira-claim` and sends a `Claim` event through `spira-lc` | none | `WORKING`, with holder and lease |
| 5 | Work | `dwarf` prepares `<run>/worktree/<bead>` on branch `spira/<bead>`, renders the brief and runs the agent, whose output is read through an adapter into `<run>/<bead>.saga`; the session uses `work` | none; the dwarf's heartbeat renews the lease | `WORKING` |
| 6 | Submit | `work submit` runs the repository's checks and records a work request | `broker.exec` runs it with `spira-lc work-exec` | `SUBMITTED` at the tip |
| 7 | Tear down | `dwarf` verifies the outcome from facts and runs the fast tier on the branch | none | `SUBMITTED`, or `REWORK` on a red |
| 8 | Queue a gate | `landing-pass land` screens the branch and writes a job into the gate queue | `landing-start` starts the unit | `SUBMITTED` |
| 9 | Gate | `gate` merges the branch onto the landing ref, runs fences and tests, and calls `spira-lc certify` | `gate.worker` claims the job, starts the gate unit and files the verdict | `CERTIFIED`, or `REWORK` |
| 10 | Screen | `sift` checks the tip still merges, is no duplicate and breaks no policy; `rebase-stale` repairs a tip that only fails to merge | `sift` | unchanged, marked sifted; or `REWORK` |
| 11 | Cut a round | `batcher` picks members; `batcher-cut` merges them and calls `queue round open`, which calls `spira-lc cut` | `batcher.local` | `IN_DELIVERY` |
| 12 | Certify the round | `round-vm` runs the pass on the host or in a machine; `queue` records each pass boundary and, on green, the certificate | `batcher.local` (legs as units) | `IN_DELIVERY` |
| 13 | Handle a red | `batcher` attributes each failure; `queue round eject` returns the owner; a failed suite may go to a `mender` dwarf | `batcher.local`, `queue.step` | ejected member: `REWORK` |
| 14 | Land | `queue round land` requires the certificate for the head's tree, fast-forwards the local landing ref and calls `spira-lc land` | `batcher.local` | `LANDED` |
| 15 | Activate | for the harness's own repository, `release build` from the round's binaries, then `verify` and `activate` | `batcher.local` (part of the landing) | `LANDED` |
| 16 | Publish | `queue publish` opens the publish pull request; `queue publish-settle` follows it to merged | `publish`, which publishes the pull request's `pr/<repo>/<n>` topic after each read | `LANDED` |
| 17 | Close out | `spira-lc reconcile-content` sets the content status; `rebase-stale` rebases certified beads left behind; `hel` removes the branch and worktree; `gh-intake` comments on and closes an originating issue | `content.close`, `hel.sweep`, `hel.reap_terminal`, `intake.gh_closeout` | `LANDED` |

Notes on the path:

- A request for a builder is filed for Skuld first. A `skuld` session adds a cover sheet to the same bead,
  and the bead then enters step 1's `READY` as a builder's.
- A session runs on the host, or on a registered executor. A box, a rootless container for a session, is
  built into `dwarf`, but no shipped tool asks for one, so every session starts on a host.
- Steps 4 to 7 happen inside the dwarf's own unit. The scheduler only learns the unit ended.
- At any step the bead may carry a hold. An ask hold stops it until the operator's reply is applied.
- A dwarf that dies leaves a lease that lapses; the `dead-holder-reclaim` decider sends `HolderDead` and the row returns to
  the state it was claimed from.
- For a `push` or `hold` repository the path ends at step 9: `landing-pass land` lands the gated branch
  itself or records it as held. For a `pr` repository the task `landing` runs `landing-pass --pass`, which
  opens a pull request per branch and records its merge. For `queue.forge`, step 12 is one batch pull
  request judged by the forge, opened by `batcher.forge` and settled by `queue.step`.
- Activation (step 15) publishes `release/active` and restarts only the services whose inputs changed, the
  store server first. It follows the fast-forward and never undoes it: when the build, verification or
  activation fails, `current` stays where it was, the failure is reported as `LAND DEPLOY FAILED`, and the
  landing stays recorded. An activation that changes the saga version first lets running sessions finish.
- Landing a round archives its head under `refs/archive/rounds/<n>` in the repository, which is what
  `queue rollback-local` returns to.
- Every request to the store server carries a deadline, `spira.lc_request_deadline_ms`. A request that
  cannot finish inside it answers "cannot tell", which is safe to retry: the store client sends it again,
  as it does through a restart, backing off until `spira.lc_retry_budget_ms` is spent.

Read more: [dwarves and work](components/dwarves-and-work.md), [gates and tests](components/gates-and-tests.md),
[rounds and landing](components/rounds-and-landing.md),
[configuration and releases](components/configuration-and-releases.md).

## Data flows

### Lifecycle events

Every state change is an event sent to `spira-lc`, over its socket or through the program. The service
applies the state machine in one transaction and records an audit event. Three things follow from each
committed change:

1. The store's change feed (`watch`) reports it. Projections in the scheduler, the cockpit reads and the
   web view update, and the scheduler's `store.changed` source wakes the tasks that declared they read the
   changed key prefix.
2. The store's bridge publishes the bead's new state on the topic `bead/<id>/state` (and `ask/<id>`,
   `incident/<ref>` for those records).
3. The scheduler runs `tsd-lifecycle-export`, which copies the audit log into the `bead-stage` series that
   dashboards read.

### Topics

Publishers send JSON values to the broker through `spira-pub`. Retained topics hold current state; the
rest are passing events. The main families:

| Family | Publisher | Meaning |
|---|---|---|
| `bead/<id>/state`, `ask/<id>`, `incident/<ref>`, `rework/<repo>/<item>` | the store's bridge | lifecycle facts |
| `session/<bead>/...` | `dwarf` | a session started, is ageing, ended |
| `gate/<repo>/<bead>`, `round/<repo>/<batch>` | `gate`, `landing-pass`, `gate.worker`, `queue`, `round-vm` | judgement in progress and its result |
| `pr/<repo>/<n>`, `issue/<repo>/<n>` | scheduler tasks | forge state |
| `ref/<repo>/<refname>` | `queue`, the scheduler's queue step and publish, `landing-pass` | a git ref moved |
| `unit/<name>/ran` | `unit-run` | how a user unit's last run ended |
| `watch/<task>/<subject>` | scheduler watch tasks | a standing condition |
| `alarm/<key>` | `heimdall`, `incident`, `strand`, `watchdog` | a standing alarm |
| `mail/<mailbox>/<id>` | the scheduler's mail task | unread mail |
| `release/active` | `release` | the release in force |
| `publisher/<name>`, `subscriber/<name>` | every client; the broker as last will | presence |

`spira-sub run` holds a session's filters, drops values that are not news, and sends each piece of news as
one line to the session's channel plugin. The line is repeated until the session's transcript shows it.

### Metrics and logs

Programs report through `spira-otel` and `tsd`. A one-shot program pushes a count and a duration at exit.
The store server emits a span per call. Components append observation rows in named families, either to
files under `<run>/tsd/` (families read on the landing path) or to the metrics store. The telemetry
collector takes OTLP from each component and forwards to the metrics and log stores, which the dashboards query.

Two rules hold throughout: a telemetry write never blocks or fails the work, and a read that could not
reach its store returns a named error, never an empty answer.

### Mail

`mail send` checks a message, files an ask when it is a question, and writes it into a maildir under
`<mail>`. The scheduler's `mail.arrived` source watches the mailboxes; `mail.wake` wakes a mailbox's
reader, and `mail.answers` applies each reply to its beads (note the answer, close the ask, lift the
hold). The operator replies from a mail client that submits over SMTP to a listener inside the scheduler.
A dwarf receives its mail through a hook that adds new messages to its session after each tool call.

Read more: [messaging and law](components/messaging-and-law.md), [foundations](components/foundations.md).

## On-disk layout

```
<releases>/
  <sha>/               one release, read-only: bin/, spira/, systemd/, model-bin/, MANIFEST
  current              symlink to the release in force, replaced by atomic rename
<run>/
  worktree/<bead>/     a dwarf's git worktree, on branch spira/<bead>
  worktree/.gate.*     gate worktrees; the round worktree also lives under worktree/
  <bead>.saga          the record of a session, one entry per line
  <bead>.log           the agent's raw output; <bead>.system.md and <bead>.task.md are its brief
  dwarf-ledger.log     one line per dwarf born, awake and done
  gate-worker/         the gate queue: inbox/, claimed/<slot>/, done/
  verdicts/            cached gate verdicts and tree certificates (trees/<repo>/<tree>)
  rounds/              per-round results, result line and last event
  rounds-pace/         per-repository round pacing and pause files
  landing.log          one line per queue and round event
  release/             activation history, hotfix record, per-release state records
  tsd/                 observation families as JSON-lines files
  otel/                log records the collector tails
  lc-ship/             staged snapshots and revision-log runs awaiting upload
  world.halted         halt stamp; world.draining is the drain stamp
  watchdog-incident.json  the watchdog's open incident
<queue_dir>/<repo>/    the queue directory: the per-repository lock, and key=value files for the
                       open forge batch, the publish pull request and round sequence numbers
<mail>/<mailbox>/      maildirs: tmp/, new/, cur/
```

The control store's file is at the path named by `SPIRA_LC_STORE_PATH`, the planning store's data
directory at the one named by `SPIRA_DOLT_DATA`, and the round machine pool's state under
`SPIRA_ROUND_VM_STATE_DIR`. Sockets and the ops document `snapshot.json` live in the user's runtime
directory, which is memory-backed. In each repository, a bead's branch is `spira/<bead>`
and finished branches are archived under `refs/archive/`.

Only `hel` may delete a worktree or a bead branch. Its single path refuses while anyone holds the worktree
and saves uncommitted work under `<run>/reaped/` first.

## Failure model

### What a stop does

`world stop` writes the halt stamp `<run>/world.halted`, sends `scheduler halt` to the control socket,
stops the units of the chosen planes and stops each live dwarf, leaving its bead and branch in a true
state. The scheduler process keeps running, halted: it holds every work-plane effect in order and still
runs probes and signal-plane effects, so it can report and page. The scheduler, the stores and the
watchdog are never stopped by a stop. `world start` removes the stamp and resumes; held effects are then
requested in the order they were held. `world drain` stops new work and waits for live dwarves to finish.

### What survives a restart

| What restarts | What survives | What is lost or redone |
|---|---|---|
| Scheduler | Task state, the schedule, the halt and held effects (all in the journal); every transient unit already running, which the service manager owns | Each effect that was open is reported to its task as lost; the task observes again and decides. Timers are in memory; calendar tasks run one catch-up pass. |
| Store server | Everything committed; receipts, so a repeated write is not applied twice | The head revision jumps, so readers below the kept history reload. The scheduler retries a commit that answered "cannot tell". |
| A dwarf | The branch, the worktree, the lifecycle row | The session. The lease lapses and the bead returns to be claimed again; the next brief shows what came before. |
| A round pass | The round record and its pass number | The pass ends `incomplete`, nobody is blamed, and it is run again within limits. |
| Broker | Nothing is persisted | Publishers that hold state republish it when the socket returns; nothing is delivered while it is down. |
| The machine (power cut) | The control store up to its last synced commits, plus the off-box copy; the planning store's durable copy | The last commits before the cut may be lost; revisions are never reused for different contents. |

A handler that panics or keeps stalling is quarantined: its stream is set aside with a poison row and the
other tasks run. An activation that fails after `current` moved restores the previous release, unit files,
configuration and restarted units; `release rollback` does the same on request.

### What the watchdog does

Two things watch the scheduler from outside. The service manager kills and restarts it when its watchdog
pings stop for 30 seconds. Separately, `spira-watchdog pass` runs on its timer and depends on nothing the
loop provides except the status request. It reads the unit's state and the time of the last committed
turn. If the unit is absent it starts it; if turns have stopped it restarts it; starts are spaced with a
doubling delay. After two starts in one incident it pages the operator once, and it holds the topic
`alarm/watchdog` until a healthy pass.

Inside the loop, the detectors of [detection and repair](components/detection-and-repair.md) watch
everything else.

Read more: [runtime](components/runtime.md).

## Crate map

The workspace's crates are documented in fifteen groups. Each crate has its own `README.md`, linked from
its group document.

| Group | What it holds |
|---|---|
| [Foundations](components/foundations.md) | Operating-system ports with simulated twins, path constants, test scaffolding, telemetry, and the feeders of the observation stores. |
| [Configuration and releases](components/configuration-and-releases.md) | The key registry and `spira.toml`, releases and activation, the installer, `doctor`, `skew` and the repository contract. |
| [Stores](components/stores.md) | The control store's contract and SQLite engine, the client, the projection, planning-store persistence and the web view. |
| [Lifecycle](components/lifecycle.md) | The state machines, `spira-lc` (the one writer), and the analyser that refuses other paths to lifecycle. |
| [Runtime](components/runtime.md) | The event engine, the scheduler service, the watchdog, suspensions, and the `world`, `dwarves` and `slay` controls. |
| [Runtime tasks](components/runtime-tasks.md) | The catalogue of every task the scheduler hosts: trigger, reads, writes, library, failure. |
| [Dwarves and work](components/dwarves-and-work.md) | The dwarf runner, the `work` client, claim ranking, the call planner, bead filing, and the tending personas. |
| [Gates and tests](components/gates-and-tests.md) | The gate, the test runner and sandbox, the test registry, the use-case catalogue and the static fences. |
| [Rounds and landing](components/rounds-and-landing.md) | The merge queue, round membership and attribution, the landing pass, the screen, round machines, cleanup and the forge seam. |
| [Detection and repair](components/detection-and-repair.md) | The reconcilers, liveness and stall detectors, incidents and alarms, and disk reclaim. |
| [Messaging and law](components/messaging-and-law.md) | Publishing and subscribing to topics, mail and asks, statutes and runbooks. |
| [Cockpit](components/cockpit.md) | The terminal layout, the collector and ops pane, ask tools and the review flows. |
| [Intake](components/intake.md) | Work entering from forge issues, shared-crate releases, product hosts and runtimes leaving support. |
| [Simulator](components/simulator.md) | The seeded virtual-time loop, effect doubles and scenarios. |
| [Scripts, units and workflows](components/scripts-units-and-workflows.md) | The shell layer, the unit templates, the CI workflows and the top-level files. |
