# sim

`sim` is the simulator's event loop: a library that runs actors, scripted steps and the runtime's own
workflow engine on one virtual clock, with every decision the loop makes between runs (the order of events
that share an instant, how long a run takes, timer jitter) drawn from one seeded generator. It exists so that a
run of the harness can be repeated exactly from a number. It sits on top of the [`runtime`](../runtime/README.md)
crate (scheduler, engine, virtual driver, scripted unit manager) and the simulated ports that crate re-exports
from [`ports`](../ports/README.md). Its callers are the loop world in
[`spira/sim`](../spira/sim/README.md), its own tests, and one test in `spira-runtime` that checks the table of
effect names kept here. The crate also carries a second, separate facility: the replay of captured history
slices through the lifecycle section verbs, with a check that reads them back.

The crate's package name is `sim`. The crate at `spira/sim/` has the package name `spira-sim` and builds the
program that is called `sim`; see the [group document](../docs/components/simulator.md) for how the two divide.

## Interface

### Library

| Item | Use |
|---|---|
| `Sim` | The event loop. `Sim::new(seed)` prints `sim seed: <seed>` before anything else happens. |
| `Rng` | The seeded generator (`next_u64`, `range`). `Sim::rng` is the one every decision draws from. |
| `doubles::Doubles` | An effect runner made of named closures; see "Effect doubles" below. |
| `doubles::quiet_world(effects)` | The quiet world: each named effect answers `{}`. The service's own is `spira/sim`'s `quiet_service()`, from the composed rows. |
| `weather::Weather` | What goes wrong and when: failures drawn from the seed, bad spells and scripted moments. `Doubles::under(weather, clock)` answers under it. |
| `units::with_units(doubles, units)` | Routes the unit effects (`unit.start`, `unit.stop`, ...) to a `runtime::units::ScriptedUnits`. |
| `replay::{Replay, ReplayWorld, Store, Slice, load}` | The replay of a captured slice. |
| `replay::checks` | The whole-slice check over a captured slice. |

The main `Sim` methods:

| Method | Effect |
|---|---|
| `add_actor(name, f)` | Registers an actor: a closure from the world and the generator to an `Outcome` (writes and a duration). |
| `add_scenario(name, f)` | Registers a step: a closure that receives `&mut Sim`. |
| `add_workflow(registration)` | Adds a runtime handler registration; must happen before the first workflow event. |
| `set_effects(runner)` | Sets the runner that answers in-process effects; must happen before the first workflow event. |
| `schedule_due(at, actor)`, `schedule_step(at, name)`, `schedule(at, kind)` | Queues an event at a virtual time (milliseconds). |
| `boot_workflow(at, stream, tag, body)` | Hands an event to a stream's handlers without journaling it, as the service boots its timers. |
| `submit(at, id, stream, tag, body)` | Submits a journaled event to a stream. |
| `step()`, `run()`, `run_until(limit)` | Runs one event, all events, or all events up to a time. |
| `is_running(actor)` | Whether the actor's pass is still running. |
| `trace_signature()`, `workflow_trace()`, `workflow_projection()`, `effects_run()` | What the run did. |

### Data files

| File | Format | Read by |
|---|---|---|
| `fixtures/replay/<slice>/*.ndjson` | one typed JSON record per line; seven files per slice | `replay::load` |
| `fixtures/replay/landed-20d.tsv` | per-day landing counts | a test here and a test in `spira-lc` |

The crate reads no configuration keys, publishes to no topic and is started by no unit or hook.

## State it owns

None on disk. A `Sim` holds its world (a string map), its trace, the runtime's in-memory journal and the virtual
clock; all of it ends with the process. The files under `fixtures/` are inputs and are never written.

## How it works

### The event loop

Virtual time is a count of milliseconds from zero. `Sim` keeps a `runtime::scheduler::Scheduler` seeded with
the run's seed. Every call to `schedule` draws one number from the generator as the event's tie-break and gives
the event a sequence number, so two events at the same instant run in an order that depends only on the seed.
`step` pops the next event, moves `now` and the virtual clock straight to its time (empty time costs nothing),
handles it, and appends a `Traced` row (`time`, `kind`, `coalesced`) to `Sim::trace`.

| Event kind | Scheduled by | What `step` does |
|---|---|---|
| `Due(actor)` | `schedule_due`, or a workflow effect named after an actor | Runs the actor unless it is still running; see below. |
| `Complete(actor)` | the loop, at `now + duration` | Marks the actor idle and completes any workflow effect it ran for. |
| `Step(name)` | `schedule_step` | Calls the registered closure with the simulator itself. |
| `Start(payload)` | `boot_workflow` | Starts an unjournaled event on a workflow stream. |
| `Submit(payload)` | `submit` | Submits a journaled event to a workflow stream. |
| `Tick` | the loop, at the engine's next timer time | Nothing itself; it gives the engine a turn. |

### Actors

An actor is one pass of some periodic job. When its `Due` event runs and the actor is idle, the closure is called
with the world and the generator and returns the keys it writes and how long the pass takes. The loop schedules
the matching `Complete` that far ahead. A `Due` that arrives while the actor is still running is not run: it is
traced with `coalesced = true`, which is how a timer that elapses during a pass behaves.

An actor's writes enter the world when its pass starts.

### Workflows

A workflow is a `runtime::Registration`: the same handler registrations the service runs. The engine is opened
lazily, at the first `Start` or `Submit`, over an in-memory journal, the simulator's virtual clock, the
registrations and the seed, inside a `runtime::host::VirtualDriver`. After every `Start`, `Submit`, `Tick` and
`Complete` the loop pumps the driver:

1. `settle` lets the engine handle everything it can, answering each requested effect from the effect runner.
2. A pending effect whose name equals a registered actor's name is not answered by the runner. The loop
   schedules that actor due now, and when the actor completes it reports the effect succeeded.
3. If the engine has a timer pending, the loop schedules one `Tick` at that time (once per distinct time).

Until `set_effects` is called the runner is an empty `Doubles`, which refuses every effect with the text the
production runner uses for an unknown name.

### Effect doubles

A double is a closure from an effect's input string to `Ok(output)` or `Err(reason)`, registered under the
effect's name. `Doubles` implements the runtime's `EffectRunner`, records every name it was asked for in order
(`asked()`), and refuses a name it has no double for with `no runner for effect <name>`, so a handler sees what
it would see live.

`quiet_world` builds the quiet world from effect names, and `spira/sim` passes it those the composed rows declare: every effect succeeds with `{}`, so an act does nothing and an observe whose snapshot needs fields reads
as no answer and its task stays idle. A scenario replaces only the doubles it cares about.

### Failures

`weather::Weather` decides, for each ask, whether it fails, and how. There are seven failures: a step that ends
badly or is killed (`step-ends-badly`), a question given no answer (`no-answer`), a request refused
(`refused`), work done whose answer was lost (`answer-lost`), an answer that arrives after the asker went on
(`late-answer`), a message that comes twice (`twice`) and the main process dying and starting again (`restart`).
Chance comes from the seed alone: whether an ask fails depends on the seed, the name asked and how many times
it was asked, not on what else was asked, so one seed plays one run. A bad spell makes every ask of one service
(the first word of an effect's name) fail for some minutes, and every spell ends. A `Moment` asks for one exact
failure on one name at or after one time, once. `Weather::from_seed` draws nothing at or after the time it is
given, so a run goes on quietly after the last bad moment. `Doubles::under` answers the first four; the loop
world in [`spira-sim`](../spira/sim/README.md) asks for the rest where the step starts, the message is delivered
and the engine is opened.

### Replay of a captured slice

A slice is a directory of seven NDJSON files recorded from the harness's own history: round state changes,
lifecycle transitions, certification passes, red attributions, landings, stops, and alarm attempts. Repository
names, bead ids and commit ids in them are anonymised. `replay::load` types every line (unknown fields are
refused) and orders the records by their stamp; lines of the same second keep a fixed file order.

`Replay` puts a slice on a `Sim`. Each record is applied at its recorded time to a `ReplayWorld`, a typed
summary of the day so far: open rounds, each repository's latest round, bead states, pauses and halts, counters,
and the list of typed events (`spira_lc::goodput::LoopEvent`) that goodput is computed from. Two kinds of hook
run over the slice's window:

| Hook | Registered with | Runs |
|---|---|---|
| publisher | `register_publisher(name, period_ms, f)` | every period from the window's start; reads the world and writes sections to the store |
| pass | `register_pass(f)` | every 60 virtual seconds, one millisecond after the minute; reads the store |

The store is the state-store contract's in-memory backend on the replay's clock, reached only through
`spira_lc::sections::run`, the same code the `spira-lc` section and lock verbs run. No hook changes the
replayed world: what happens next is what the record says happened.

`replay::lifecycle` is a replay-only publisher of the `Lifecycle/all` section: goodput over the trailing hour
and day, in total and per repository, with a below-floor condition. The one check in `replay::checks` replays
the one-day slice with that publisher, reads the section back each pass, and asserts that a repository whose
rounds were stacked on a stuck parent shows its one-hour landing rate fall below its day rate for as long as the
stack stands.

## How it fails

| Trigger | What happens | What clears it |
|---|---|---|
| `schedule` with a time before `now` | panic `event scheduled in the past` | schedule at or after `sim.now` |
| a `Due` or `Step` naming an unregistered actor or scenario | panic `unknown actor <name>` / `unknown scenario <name>` | register it before running |
| `add_workflow` or `set_effects` after the first workflow event | panic naming the late call | set up workflows before the first `boot_workflow` or `submit` runs |
| an effect with no double | the effect fails with `no runner for effect <name>`; the handler sees a failed effect | add a double, or start from `doubles::quiet_world` |
| `replay::load` on a line that does not fit its record type or stamp | `Err("<file>:<line>: <reason>")` | re-capture the fixture; fixtures are not edited by hand |
| `Replay::from_dir` with an empty window | `Err("the window ... is empty")` | pass start before end |
| `replay::fixtures_root` with no fixtures directory | `Err("<dir>: no captured fixtures")` | run from a checkout that holds the slices |

## How it is tested

Unit tests in `src/` cover seeded tie order, the unit doubles and the fixtures root.

The crate has no `tests/` target and its dev-dependencies do not include `spira-runtime`. What ran the world end to end
is a scenario of [`spira-sim`](../spira/sim/README.md)'s test program, played by the built `sim`.

