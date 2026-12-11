# Runtime tasks

The scheduler process (`spira-runtime`) hosts every periodic and event-driven job of the harness as a
**task**: a named handler registered with the event engine of the `runtime` crate. This document is the
catalogue of those tasks. The engine itself (journal, timers, effect pools, halt) is described in
[runtime.md](runtime.md); this page says what each hosted task is for, what starts it, what it reads and
writes, which library crate holds its logic, and what happens when it fails.

## What a task is

A task is one row of type `task_kernel::Task`, declared by the group crate that owns its logic
(`tasks-sentinel`, `runtime-watchers` and the rest). No file lists every task: the
service composes the groups it depends on, and a row declares everything the host needs to know about
the task without running it:

- **`name`:** The dotted or hyphenated name the task registers under. It is the name its `task.toml` declares, the name used in `SPIRA_TASK_MODE_OVERRIDES`, and the name in the scheduler's status output.

- **`reads`:** What the task reads from the control store, as key prefixes, so the engine can wake it on a change (see below).

- **`plane`, `signal`:** Which effects keep running through a halt (see below).

- **`boot`:** The tick a cause wakes the task with: an id, the task's stream, and the tick kind. The first one after a start carries the boot body. Starting the process runs none.

- **`cadence_ms`:** The least time between two ticks. For a calendar task it is the first elapse.

- **`topics`:** MQTT filters (`+`, `#`). A message on a topic one selects runs the task, which reads it from `Ctx::delivered`. A run carries the newest payload of each topic heard since the last run, not each message, so a declared topic states what stands (a retained value), never one-shot events.

- **`effects`, `runners`:** Every effect or probe name the handler may ask for, and the function that runs each one.

- **`keys`:** Every configuration key building the task reads. `Settings::from_lookup` reads exactly these, so an undeclared key cannot be read and an unresolvable one refuses the boot.

- **`build`:** Builds the `runtime::Registration` (the handler plus the row codec for its carried state).

`spira-runtime`'s `groups::all()` walks the rows of every composed group in `groups::GROUPS` order.
`runtime_host::Composition` registers them and declares their ticks, so a task
that has a row is a task a cause can wake. A group names what it asks of the service in a `Host` trait over
the effects (and, for `runtime-watchers`, a `Config` trait over the settings); the service implements them in
`spira-runtime/src/hosts/`.

### What a decider's directory declares

A decider's row is composed by the build from its directory, `deciders/<name>/`. `task.toml` names the
task, its mode, what wakes and what it reads, its effects and config keys. The decider's code
(`Decider` consts) says the rest of what wakes it: `WATCHES`, `ARRIVALS` (watched, and a removal there
wakes nothing), `Watch::EachRepo` (one directory for each registered repository), `UNIT_KEYS` and
`UNITS` (units whose end wakes it, by config key and by fixed name), `UNITS_PAST_GAP` (a unit's end waits
no gap), `DELIVERS_KEYS` (the keys under `wakes` that moved arrive in `Input::delivered`) and `period_ms`.

What a release in force cannot read lives in `row.toml` beside `task.toml`, which no reader of
`task.toml` opens:

- **`period`:** `[period]` with a `duty` (`heartbeat`, `sampler`, `probe`, `poll`, `backstop`) and a
  `why`, the reason the task has no cause to wake on. A period with no reason is refused at build,
  naming the file. Its length is the decider's `period_ms`.
- **`stream`, `tick`:** The stream the task journals on and the tag it wakes with, where they are not
  `watch.<name>` and `<name>.tick`. A task moved from a group crate declares the ones it had, and its
  carried state and the events other tasks send it stay where they were.
- **`[pools]`:** The pool (`store`, `unit`, `git`, `forge`, `host`, `container`, `broker`) each of the
  decider's own requests runs in, as `"<request>" = "<pool>"`. A request is pooled by one declaration; a
  request nobody pools runs in `Host`. The requests several tasks share are classed where they run.

### The handler shape

A handler is pure. It receives one event and a projection of its own stream, and returns commands
(`runtime::event::Command`). It performs no IO itself. The shapes the task modules share are:

- **Tick, observe, decide, act.** A tick asks for one **probe** (a memory-only read that is never
  journaled) and arms the next tick with a `Timer`. The probe's answer is a snapshot. A pure `decide` over
  the snapshot and the **carry** (the task's state, read back from its own stream) returns the writes as
  **effects** (journaled requests with a deadline and an idempotency key). The carry is emitted only when
  it changed, so an idle tick journals nothing.
- **Machine.** The same, plus long legs that run as transient units. The task starts a unit with the
  shared `unit.start` effect and the leg ends when the `unit.ran` source reports the unit's exit. The carry
  names the phase, and every move is checked against the task's transition table.
- **Calendar.** The tick is the next elapse of a calendar expression (`runtime::calendar`), optionally with
  a seeded jitter. Timers live in memory, so the carry records the last fire and the first tick after a start fires one
  catch-up pass when a slot was missed across a restart.
- **Source-driven.** No timer of its own: the task hears an event that a **source** submits.

The shared plumbing lives in `task-kernel`: `akit.rs`, `kit.rs` and its `hosted!` macro, `pattern.rs` and `flow.rs`.

### What triggers a task

- **Start:** Nothing runs because the process started. A row runs when a cause delivers: a retained topic, its files (each delivered once at start), the store views' first load, a unit's end, its period, or a restored `Due`.

- **Interval:** The handler arms `Command::Timer` one cadence ahead. One timer is pending per (stream, tag); arming again replaces it.

- **Calendar:** The cadence key holds a calendar expression; the handler arms the next elapse.

- **Store change:** `reads: Reads::Only(prefixes)` registers a `runtime::Wake` with `polls: false`: the task runs when the `store.changed` source reports a change under a prefix, or at a time it asked for with `Command::Due`, and otherwise does not poll. `Reads::Polled(prefixes)` wakes it early on a change, at most once per cadence, and keeps its own timer. `Reads::None` and `Reads::Undeclarable(reason)` register no wake.

- **Another task:** `Command::EmitTo` puts an event on another task's stream. The routes are fixed in `task-kernel`'s `akit.rs`: each event has one fixed destination task.

- **A unit ending:** `unit.ran`, submitted by the units source, for a unit the task started. A row that declares a unit instead hears `unit/<name>/ran`, retained and published by `unit-run`, so an end made while the scheduler was stopped reaches it at start.

- **A topic:** A message on a topic the row's `topics` select, and each retained value at every subscribe. A message that arrives while an effect of the task is in flight runs it once the effect ends.

- **A ref move:** `ref/<repo>/<refname>`, published by the component that moved the ref. No row watches a ref file, so a move nothing publishes runs nothing: a builder's own commits, a branch made or deleted outside the movers, and a fetch made by `dwarf`, `skew` or the `hel` command. The fetches, pushes and rebases of the queue, the runtime, `landing-pass` and `rebase-stale <bead>` publish what they move. A row names `LAND_REF_TOPICS` or `PUBLISH_REF_TOPICS`, spelled out per registered repository when it is built, or a static `ref/` filter.

- **A world stamp or stop:** `world/state` or `stop/#` in the row's `topics`. A write to the stamp, scoped-stop, hold or capacity-pause files wakes no row; the row still reads them.

- **A gate yield, no-verdict, queue throttle or lapsed claim:** `gate/+/yield/record`, `gate/+/+/noverdict`, `throttle/queue` or `claim/+/lapsed` in the row's `topics`. A write to `gate-yield/`, `noverdict/`, `queue-throttled` or `lapsed/` wakes no row.

- **A source:** `mail.arrived`, `margin.changed`, `wake.sweep_found` and the other source events.

No task is run on demand by name. The control socket can submit an event to a stream, which is how tests
and operator tools tick one.

### Modes, planes and classes

Each task declares its name and default mode in a `task.toml` beside its code. A task runs in its declared
mode unless `SPIRA_TASK_MODE_OVERRIDES`, a list of `name=observe|act` entries read once at boot
(`modes.rs`), names it; an override naming no declared task is refused at start-up and by
`spira-runtime check-config`. The build reads the `task.toml` files and generates the table the scheduler
iterates. In `observe` mode a
task's probes run and each effect is journaled as `effect.shadowed` without running. In `act` mode both
run.

A halt of the scheduler holds effects on the `Work` plane and lets effects on the `Signal` plane run, so a
stopped world can still page the operator. A row is `Signal` as a whole or
lists individual effects in `signal`. `watch.publish` is on the signal plane for every task. An effect that writes the lifecycle
store, starts a unit or touches git may never be on it.

Each effect name runs under an effector class (the group's `CLASSES`, and the composition's for the effects no one group owns): `Store`, `Unit`, `Git`, `Forge`, `Host`,
`Container` or `Broker`. Each class has its own permit pool, so a slow class cannot take another's
permits. An effect with no class row is refused by a test rather than defaulted.

Several effects are shared rather than owned by one row (`groups::SHARED`): `watch.publish`, which holds a
task's standing conditions on a retained broker topic `watch/<row>/<subject>`, and the unit verbs
`unit.start`, `unit.stop`, `unit.restart`, `unit.facts` and `unit.start_installed`.

### How tasks fail, in general

These rules apply to every entry below. Each entry's **On failure** only adds what is specific.

- A handler that is not subscribed to `effect.failed` or `effect.timed_out` does not hear the failure. Its
  next tick observes the world again and decides afresh. This is the common case for the simple watchers.
- A handler that is subscribed gets the outcome as input to `decide`. An effect that was in flight at a
  restart is reported as lost, which is neither success nor failure; tasks that care name what they do
  with it.
- No task repeats a timed-out act without observing first (the group crates' tests drive their rows under
  timeouts to hold this).
- A `decide` that returns a refusal writes nothing. The reason is set as a field `<task>.refused` on the
  wide event of that dispatch.
- A handler that panics has its stream quarantined; the other streams continue.
- A configuration key that does not resolve refuses the boot of the whole process, naming the task.

## The groups

Each group crate declares its own rows in its `TASKS` list; the service composes them in
`spira-runtime/src/groups.rs`. The letters a task page gives its name are its group.

| Letter | Group crate | Shared kit |
|---|---|---|
| `CORE` | `runtime-watchers`: the service's own watchers; its `checks` module holds the engine checks (`heartbeat`, `topic-feed`, `wake-audit`), which are no task | `runtime-watchers/src/` |
| `a` | `tasks-sentinel`, `tasks-batcher`, `tasks-landing`: dispatch, gating, rounds, landing | `task-kernel`'s `akit.rs` |
| `c` | `tasks-sweeps` | `task-kernel`'s `kit.rs` |
| `d` | `tasks-watch`: watcher and alarm timers | `task-kernel`'s `pattern.rs` |
| `f` | the fleet and intake tasks, each a decider under `deciders/` | `task-kernel`'s `flow.rs` |

## Where a task's page lives

Each task has a directory, `<group crate>/tasks/<task name>/`, holding its declaration, `task.toml`, and
its page, `catalogue.md`: Trigger, Reads, Writes or publishes, Library and On failure. The letter in a
page's heading is the task's group above. The module of a task is
`<group crate>/src/<name with dots and hyphens as underscores>.rs`, except in `runtime-watchers`, where the
directory holds the task's code too: `task.rs` and its row, `row.rs` with the row's effect classes, and as the
task needs them `config.rs` (its pinned config), `reads.rs` (its snapshot reads) and the host bindings
`spira-runtime` compiles from the directory, `host.rs` over its effects and `settings.rs` over its settings.
Removing such a task is deleting its directory.

List the pages with `git ls-files '*/tasks/*/catalogue.md'`, and the declarations with
`git ls-files '*/task.toml'`. A task is added, moved or removed by editing its directory alone.

In a page, "cadence" without a number means the interval comes from the named configuration key.
"Probe" means the read is not journaled.

## Sources

Sources are not rows. Each is a `runtime::sources::Source` that the host registers
(`runtime-host/src/sources/mod.rs`) and that submits events from outside the engine. None runs under
virtual time, where a scripted source stands in.

The SMTP submission listener is not among them: it is the source program `source-submission`, which
the scheduler starts, keeps running and speaks to over the program's socket. It delivers each
accepted message into the mailboxes and publishes `submission.accepted` (the client hears `250` only
once the scheduler has journaled it, `451` otherwise) and `submission.refused` on the `submission`
stream; no task subscribes to either. It is dormant when its address, certificate, key, password or
sender is empty. `submission-provision`'s reload is a message to that program, answered with where it
listens or why it is dormant; it fails naming `source-submission` while the program is not running.

| Source | Backend | Event and consumers |
|---|---|---|
| `mail.arrived` | File watches on `new/` and `cur/` of every mailbox named in `SPIRA_MAIL_READERS`; one catch-up submit per mailbox with unread mail at start | `mail.arrived` on `mail/<mailbox>`; heard by the tasks that declare it |
| `unit.ran` | The unit manager's completions: the user service manager over its bus, or the child-process backend | `unit.ran`; heard by every task that starts a unit |
| `store.changed` | The control store's watch feed | Keeps the in-process store views current and wakes rows by their declared prefixes |
| `margin.changed` | A long-poll on the review reader's change feed; dormant while `SPIRA_MARGIN_URL` is empty | `margin.changed`; heard by the task that declares it |
| `topic.changed` | One MQTT subscription to the broker for every filter a row declares (`topics`); dormant while no row declares one. The broker says each retained value again at every subscribe | `topic.changed`, each running the rows whose filters select its topic, the message in `Ctx::delivered`; `topic.feed`, heard by the task that declares it |

## What each area of tasks is for

### Intake

These tasks turn something outside the harness into a bead, or file the bead that asks a persona to do
scheduled work. See [intake.md](intake.md).

### Dispatch of dwarves

These tasks decide which rune gets a session and start it. See [dwarves-and-work.md](dwarves-and-work.md).

### Gating

These tasks screen submitted work and run the per-branch gate. See [gates-and-tests.md](gates-and-tests.md).

### Rounds and landing

These tasks cut rounds, certify them, land the result and publish it to the forge. See
[rounds-and-landing.md](rounds-and-landing.md).

### Detection and repair

These tasks watch the harness itself, raise conditions and alarms, and apply bounded remedies. See
[detection-and-repair.md](detection-and-repair.md).

### Cockpit and operator surfaces

These tasks keep the operator's panes, mail and session alive. See [cockpit.md](cockpit.md) and
[messaging-and-law.md](messaging-and-law.md).

### Housekeeping

These tasks reclaim disk, ship backups, prune history and keep mirrors current.

## Contracts with the other groups

- **Runtime** ([runtime.md](runtime.md)) provides the engine, the journal, the effect pools by class, the
  unit manager port, the calendar parser and the task rig the acceptance tests drive every row with.
- **Stores** ([stores.md](stores.md)) provide the lifecycle store's socket client, the `store.changed`
  feed and the in-process views that probes read through.
- **Configuration** ([configuration-and-releases.md](configuration-and-releases.md)) must register every
  key a row declares; a gap refuses the boot.
- **The simulator** ([simulator.md](simulator.md)) must hold a double for every effect of every row.
- Each task's real work is in the library crate named in its entry. The task module holds only the snapshot,
  the carry, `decide` and thin runners, and a static scan in the acceptance helpers refuses a task module
  that launches a process itself.

## The sentinel's repairs

The sentinel's lifecycle repairs are five deciders under `deciders/`: `dead-holder-reclaim` (a WORKING
row whose holder is gone is reclaimed by one versioned `HolderDead` event, a `reclaimed` fact and a note,
or its live holder is asked to stop), `takeover-end`, `stale-ask-holds`, `queue-waiters` and
`red-tracker-close`. Each reads its rows as declared facts and makes its writes as `store.call` requests.
What only the host can tell (whether a holder or a session is alive, whether a repository resolves) is the
`liveness.read` fact of `source-disk`. The `sentinel-pass.*` effects other deciders request (alarms,
conditions, the queue throttle, unit starts, the epic close) are run by `worker-host`. The loop's readers
(the cockpit's sentinel age, strand's quiet check, heimdall's `sentinel-stale`) watch
`dead-holder-reclaim`, whose silence is the one that strands work.
