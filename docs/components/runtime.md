# Runtime

The runtime group is the loop and the controls around it. The harness does its periodic work, claiming
beads, gating, cutting rounds, landing, sweeping, watching, in one long-running process called the
scheduler. This group defines the contract that process is built on, hosts it, watches it from outside, and
gives the operator the verbs to stop, start, drain and resume it. The work the loop does is described in
[runtime tasks](runtime-tasks.md); this document is about the machine that runs them.

## Members

| Crate | What it is | Document |
|---|---|---|
| `runtime` | the contract: events, handlers, commands, the journal, the engine, the host loop, the unit manager port | [README](../../runtime/README.md) |
| `spira-runtime` | the scheduler service's `main` and the composition of its deciders over `runtime-host`, the host machinery: settings, registration, effect runner, sources, sink, control socket | [README](../../spira-runtime/README.md) |
| `watchdog` | the one check outside the loop; restarts the scheduler and raises an alarm | [README](../../watchdog/README.md) |
| `spira-ctrl` | the record of what an operator has suspended on purpose | [README](../../spira-ctrl/README.md) |
| `spira-world` | `world`, `dwarves` and `slay`: stop, start, drain, limit, and stop one dwarf | [README](../../spira-world/README.md) |
| `decider` | The contract a task decides under: event, time and declared facts in; effects, carried state and next wake out. | — |
| `deciders` | What each task decides, one subdirectory per task with its `task.toml`. | — |
| `task-declaration` | Reads the `task.toml` files that declare each task: name and default mode. | — |
| `task-kernel` | What every task shares: the task row, pinned settings, the effect runner and the task kit for tests. | — |
| `task-names` | The act a decision asks for, the fixed task names and hand-off names. | — |
| `runtime-host` | The scheduler's host machinery: settings, registration, control socket, status, sink and event sources. | — |
| `runtime-watchers` | The checks the engine runs for itself: the topic feed and the wake audit. | — |
| `conditions` | The watch rows' conditions as data, and the pass that decides what the broker holds. | — |
| `held-inputs` | A cheap key over what an answer read, so the answer stands while the key is unmoved. | — |
| `unit-model` | What the scheduler says of a unit it started: name, state, end and output. | — |
| `pressure-topic` | The host's pressure readings and the `host/pressure` band the scheduler publishes. | — |
| `worker-host` | Starts, stops and reads systemd units and runs commands for the scheduler. | [README](../../worker-host/README.md) |
| `worker-housekeeping` | Removes worktrees and branches, sweeps the disk, archives mail and uploads the store backup. | [README](../../worker-housekeeping/README.md) |
| `source-disk` | Reads the host's disk and git for the scheduler. | — |

## The model in brief

A task is a handler: a function from an event and the task's own recent history to a list of commands. A
command either records something (an event on the task's stream, a scheduled event) or asks for an effect,
an action outside the process whose result returns later as another event. Handlers do no input or output
themselves.

The engine takes events one at a time. For each it runs the interested handlers and then commits everything
the event caused to the journal in one write, called a turn. Effects run only after their turn has
committed. The journal is kept in the control store, reached over the socket of `spira-lc serve`.

Three properties follow, and the rest of the group relies on them.

- **Restart is cheap.** The engine reads its rows at boot and continues. It replays nothing. An effect that
  was open is reported to its task as lost, and the task decides whether to ask again.
- **One gate stops the work.** A halt holds every work-plane effect in the order requested and a resume
  releases them. Signal-plane effects, the ones that report, continue.
- **A fault is contained.** A handler that panics or hangs is quarantined; its stream is set aside and the
  other tasks run.

## The main flow

**Starting.** The unit manager starts `spira-runtime serve` after the lifecycle store. The service resolves
and pins every setting, opens the engine from the journal, starts halted if `<run>/world.halted` exists,
declares each task without running it, starts its sources, binds the control socket, and reports ready.

**Running.** An event arrives from a timer, a source or a finished effect.

1. The host hands it to the engine on the turn thread.
2. The engine calls the handlers and commits the turn through `SocketJournal`.
3. The host gives each new effect to a worker, subject to the cap of its class.
4. The runner in `spira-runtime` performs it: a store call, a unit start, a git or forge call, a publish.
5. The outcome is submitted as an event and the cycle repeats.

Between events the loop sleeps until the next due time, never longer than a third of the unit manager's
watchdog period, and kicks that watchdog from the loop thread. A task that declares the store prefixes it
reads runs when a key under one changes, when its timer is due, or when the sweep finds a change it was not
woken for. A task that declares none, or whose store reads cannot be stated as prefixes, is reached by
neither the change feed nor the sweep and runs on its own timer and on events sent to its stream.

An effect that passes its deadline is reported to its task as timed out and its class permit is given back;
the runner's thread is left to finish and its result is discarded.

**Being watched.** Two things watch the loop. The unit manager kills and restarts the service if kicks stop.
Separately, a timer runs `spira-watchdog pass`, which reads the unit state and the time of the last
committed turn from `scheduler status`. If the unit is gone it starts it; if turns have stopped it restarts
it; after two starts it pages, and it holds the alarm `alarm/watchdog` until a healthy pass.

**Stopping.** `world stop` writes the halt stamp, sends `scheduler halt` to the control socket, stops the
units of the chosen planes, and runs `slay` for each live dwarf. The scheduler process keeps running, halted,
so it can still report. `world start` removes the stamp and sends `scheduler resume`.

**Draining.** `world drain` writes the drain stamp and halts new work, then waits for live dwarves to end.
`world resume` lifts it.

**Changing a setting.** A config write asks `scheduler repin <key>`; the loop rereads the key at the start
of a turn when no task that uses it is mid-effect, and rebuilds those handlers.

**Suspending one part.** `ctrl suspend` records that a unit or condition is off deliberately. The repair
tasks read the record and leave the subject alone.

## State and where it lives

| State | Holder | Location |
|---|---|---|
| Task state, open effects, schedule rows, poison rows | `runtime` engine, via the journal | control store, writer `scheduler` |
| In-flight marker | `runtime` | runtime directory, memory filesystem |
| Halt, drain and cutover stamps | `spira-world` | `<run>` |
| Watchdog incident and restart count | `watchdog` | `<run>` |
| Suspensions | `spira-ctrl` | the file at `SPIRA_CTRL` |
| Wide event log | `spira-runtime` | `<run>`, read by the metrics collector |

## Contracts with other groups

**Needs.**

- [Stores](stores.md): the lifecycle store's socket for the journal and for store reads, and its change feed
  for wake-ups. The store must be up before the scheduler; the scheduler refuses to start without it.
- [Configuration and releases](configuration-and-releases.md): the config registry that every pinned key
  must be in, `check-config` run before a release is activated, and the installer that renders the units.
- [Messaging and law](messaging-and-law.md): the broker for `watch/`, `alarm/`, `mail/`, `pr/` and `issue/`
  topics, and mailboxes for notices to dwarves.
- [Foundations](foundations.md): bounded child processes, clocks, metrics and path constants.

**Offers.**

- To every task in [runtime tasks](runtime-tasks.md): the handler contract, the task table row, the effect
  classes and `TaskRig` for tests.
- To [dwarves and work](dwarves-and-work.md): the unit port that starts dwarf units, the dwarf limits set by
  `dwarves`, and `slay`.
- To [rounds and landing](rounds-and-landing.md): pauses per repository and lane, cutover mode, and the
  round drain of `world stop`.
- To [detection and repair](detection-and-repair.md): the status document, the suspension record, and the
  watcher tasks' topics.
- To the [cockpit](cockpit.md): `scheduler status` and the retained topics it displays.
- To the [simulator](simulator.md): the virtual driver, scripted sources and scripted units, so the same
  tasks run under virtual time.

## Rules a change must keep

- A handler does no input or output; anything outside the process is an effect with a runner and a class.
- A task reads no configuration after start; a key it needs is declared on its row.
- Every task declares its default mode as `observe` or `act` in its `task.toml`; `SPIRA_TASK_MODE_OVERRIDES` holds only the operator's changes.
- Only the scheduler's halt gates work. Units carry no guard of their own.
- The watchdog depends on nothing the loop provides except the status request.
