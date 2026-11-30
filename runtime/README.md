# runtime

`runtime` is the library that defines how the harness's long-running loop is built: what an event is, what a
handler may do in answer to one, what is written down before anything acts, and how the loop recovers after a
restart. It exists so that every periodic job in the harness is a small pure function inside one process,
instead of a separate timer and program, and so that the same job can run against a real clock or a virtual
one. The service [`spira-runtime`](../spira-runtime/README.md) hosts the engine with real effects; the
[`watchdog`](../watchdog/README.md), the simulator and several other crates use its ports (the unit manager,
the socket client, the wide event types). It calls the lifecycle store's socket for its journal, the system's
unit manager for units, and nothing else.

## Interface

The crate builds no program. Its library surface, by module:

| Module | What it offers |
|---|---|
| `event` | `Event`, `Kind`, `Command`, `EffectSpec`, `Outcome`, `Ctx`, `Projection`, the `Handler` trait, `Registration`, `Mode`, `Plane`, `Wake`, `RowCodec`, and the reserved event tags |
| `journal` | the `Journal` trait with `Boot` and `Turn`; `MemJournal` (memory), `FaultyJournal` (injects errors), and the error classes `Fault`, `Refused`, `CannotTell` |
| `socket` | `SocketJournal` (the journal over the lifecycle store's socket), `lc_call` (one request on any harness socket), `answer` and `answer_one` (serve that protocol) |
| `engine` | `Engine`: `open_with`, `submit`, `run`, `halt_at_boot`, `with_sweep`, `rebind`, `wake`, `status` |
| `scheduler` | the due-time heap: `push`, `pop_due`, `pop_next` |
| `host` | `serve_with` (the wall-clock loop), `ServeOpts`, `EffectRunner`, `Submit`, `Driver`, `VirtualDriver` |
| `offload`, `pools` | the worker pool for effects and the per-class concurrency caps (`PoolCaps`) |
| `sources` | the `Source` trait, scripted sources for tests, and `UnitRanSource` |
| `units`, `systemctl` | the `Units` port over the unit manager and its four backends |
| `heartbeat` | a handler that proves the loop is alive by pinging a URL |
| `marker` | `Marker` and `FileMarker`, the in-flight marker |
| `wide` | `Wide`, `Fields`, `Value`, the `WideSink` trait, `MemSink`, `NullSink` |
| `status_board`, `changes` | the status document shared with the control socket; the applied-revision counter the sweep reads |
| `rows` | splitting a handler's saved state into keyed rows |
| `calendar` | a parser and next-elapse calculator for a subset of calendar expressions |
| `holders` | find and stop processes whose working directory is under a tree |
| `usage` | sample CPU, IO, memory and disk use of dwarf control groups |
| `bridge` | translate lifecycle bead events to and from runtime events |
| `taskrig` | `TaskRig`, a harness for testing one handler |
| `conformance` | the scenario suite any engine and journal pair must pass |

A handler is one implementation of `Handler`: `interests()` names the event tags it wants, and
`handle(ctx, view, event)` returns a list of commands. The commands are the whole of what a handler can do.

| Command | Meaning |
|---|---|
| `Emit` | append an event to the handler's own stream; the newest event per tag is its saved state |
| `EmitTo` | append an event to another handler's stream, to wake it |
| `Effect` | ask the host to do something outside the process; the answer returns later as an event |
| `Probe` | an effect that only reads; kept in memory, not journaled |
| `Schedule` | deliver an event at a time; journaled, so it survives a restart |
| `Timer` | deliver an event at a time; memory only, one per stream and tag |
| `Due` | ask for the handler's tick no later than a time |
| `Note` | append a memory-only event to the handler's own view |

The crate reads one config key itself: `SPIRA_UNITS` picks the unit backend (`systemd`, `process`,
`scripted`, `cli`). `SystemdUnits` also needs the session bus the unit manager listens on.

## State it owns

- The journal rows, through the `Journal` trait: handler state, open effects, unfired schedule rows and
  poison rows. With `SocketJournal` these live in the lifecycle store under the writer name `scheduler`; the
  crate never opens the store file.
- The in-flight marker, `<runtime dir>/spira-runtime-inflight.json`, a small JSON file on a memory filesystem
  that names the handler and event being run. It is written before each handler call and removed after.
- Transient units named `spira-run-<task>-<key>` that it asks the unit manager to start for effects that run a
  program.

## How it works

**Events and streams.** An event has an id, a stream (the name of the sequence it belongs to), a kind (a tag
and a text body), a time in milliseconds, and the ids of the event that caused it. Ids are derived from the
cause, so the same input produces the same ids on every run; an id longer than 255 characters is cut to 237
and given a 16-digit hash suffix. Each registered handler, called a task, owns one stream.

**A turn.** The engine holds one first-in-first-out queue. For each event it calls every handler whose
interests include the tag, collects their commands, and then makes one `commit` to the journal that carries
everything the event caused: state rows that changed, state keys cleared, effects opened, effects resolved,
schedule rows added and fired. That unit is a turn. Nothing leaves the process until its turn has committed.
A handler sees a `Projection`, its view of its own stream: the last 1000 events are guaranteed, plus up to 64
memory-only notes.

**Saved state.** The newest event a task emitted under each tag is its carry, the state it gets back after a
restart. The engine writes a state row only when the carry's signature changes, so an idle task writes
nothing. A task may declare a `RowCodec` to store its carry as separate keyed rows instead of one, so a
change to one entry rewrites one row.

**Effects.** An effect is named, carries a text input of at most 1 MiB, a deadline and a key. The engine
journals the request, the host runs it, and the result returns as `effect.succeeded`, `effect.failed` or
`effect.timed_out` on the requesting task's stream. Only one effect per task and key is in flight; a second
request is refused. Outcomes go to the task that asked, unless a handler declares that it watches foreign
outcomes. Runners must be safe to repeat under the same key.

**Modes and planes.** Each registration has a mode and a plane. In mode `Observe` the engine records what the
task would have done (`effect.shadowed`, `emit.shadowed`) and runs only its probes; in mode `Act` it runs
effects. The plane is `Work` or `Signal`. A halt, an event `scheduler.halted` on the stream `scheduler.halt`,
holds every effect of the work plane: each becomes `effect.held` and is released in the original order when
`scheduler.resumed` arrives. Signal-plane effects, and effects a work task lists as signal effects, run
through a halt, so the loop can still report while it is stopped.

**Restart.** `Engine::open_with` reads one `boot()` from the journal and rebuilds the carries, the halt and
its held effects, the open effects and the schedule rows. It replays nothing. Every effect that was open at
boot is completed as lost: the task hears `effect.timed_out` with the body `lost at restart` and decides for
itself whether to ask again. A fired schedule row is never fired again.

**Wake-ups.** A task can declare the store key prefixes it reads. A memory-only event `store.changed` naming
a matching key arms that task's tick, no sooner than its minimum gap after the last one. A task that does not
poll loses its own timer and runs only when woken. A sweep runs at a fixed interval and ticks any task whose
reads moved without a wake-up; it reports each as `wake.sweep_found`, which is the measure of missed
wake-ups.

**The host.** `serve_with` is the wall-clock loop. Engine turns run on one dedicated thread; effects run on a
pool of 8 workers with a queue of 32. Effects are sorted into classes (`store`, `unit`, `git`, `forge`,
`host`, `container`, `broker`), each with a cap; an effect whose class is full is deferred and offered again,
and one task may hold at most half a class. The loop sleeps until the next due time, a submitted event, or a
finished effect, and never longer than `max_sleep_ms`. `VirtualDriver` is the same loop with no threads and a
clock that jumps, used by tests and the simulator.

**Units.** The `Units` port starts, stops, restarts and reads units. `SystemdUnits` speaks to the unit manager
over its bus; `ProcessUnits` runs plain child processes; `ScriptedUnits` answers from a script for tests;
`SystemctlUnits` runs a command-line program. A finished transient unit comes back as a `unit.ran` event,
routed to the stream of the task that started it.

## How it fails

| Condition | What happens | What clears it |
|---|---|---|
| A handler panics, or its commands are refused | the panic is caught; its stream is quarantined: a poison row is journaled, later events for it are not dispatched, its ticks are parked, other streams continue | removing the poison row; the engine rereads poison rows every 5 minutes while any stands |
| A handler was in flight when the process died | the marker found at start counts as a stall and is reported as a `watchdog.restart` record; at the stall limit (default 2) the stream is quarantined | as above |
| The journal answers `CannotTell` (timeout, connection lost) | the same turn is retried with a growing delay; `commit` is idempotent | the store answering |
| The journal answers `Refused` | the commit is not retried; the stream is quarantined under the handler name `scheduler` | fixing the row or width that was refused |
| Effect input over 1 MiB, or a second effect for a key in flight | the request is not journaled; the task hears a failure | the task asking differently |
| Effect passes its deadline | `effect.timed_out`; the pool slot is released | none needed |
| Effect pool full | the job is refused, never blocked on; the loop backs off 50 ms to 2 s and offers again | a worker finishing |
| An id, stream, task or key is wider than the store column | `SocketJournal` refuses before sending | shortening the name |
| A turn runs past its budget (5 s) | a wide record `loop.turn` | none; it is a measurement |

## How it is tested

Unit tests sit in each module. The integration binary `tests/it/main.rs`, behind the `integration` feature,
covers commit order, effect keys and input bounds, halt, observe mode, the pools, journal errors, restart,
the status document, `unit.ran` routing and the virtual driver. They use `MemJournal`, `FaultyJournal`,
`ScriptedUnits`, scripted sources and a virtual clock.

`conformance::run_all` is a suite of scenarios written against a `Rig` trait, so a second engine or journal
can be held to the same behaviour: a duplicate submission runs once, a failed commit is resent once, a
restart never relaunches an open effect, outcomes may arrive out of order, a panic quarantines one stream
only, halt holds and releases in order. `SystemdUnits` against a real unit manager is exercised only where a
session bus exists.
