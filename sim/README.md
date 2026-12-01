# sim

`sim` is the simulator's event loop: a library that runs actors, scripted steps and the runtime's own
workflow engine on one virtual clock, with every decision the loop makes between runs (the order of events
that share an instant, how long a run takes, timer jitter) drawn from one seeded generator. It exists so that a
run of the harness can be repeated exactly from a number. It sits on top of the [`runtime`](../runtime/README.md)
crate (scheduler, engine, virtual driver, scripted unit manager) and the simulated ports that crate re-exports
from [`ports`](../ports/README.md). Its callers are the scratch-world driver in
[`spira/sim`](../spira/sim/README.md), its own tests, and one test in `spira-runtime` that checks the table of
effect names kept here. The crate also carries a second, separate facility: the replay of captured history
slices through the lifecycle section verbs, and the `sim-replay` program that runs the checks over it.

The crate's package name is `sim`. The crate at `spira/sim/` has the package name `spira-sim` and builds the
program that is called `sim`; see the [group document](../docs/components/simulator.md) for how the two divide.

## Interface

### Program

| Program | Arguments | Behaviour |
|---|---|---|
| `sim-replay` | none, or `--fixtures <dir>` | Runs every check in `replay::checks::CHECKS` over the captured slices, printing `ok <name> (<ms> ms)` per check and `sim-replay: <n> checks passed` at the end. Without `--fixtures` the slices are read from `sim/fixtures/replay` under the checkout the process resolves. |

Exit codes of `sim-replay`:

| Code | Meaning |
|---|---|
| 0 | every check passed |
| 2 | bad arguments; prints `usage: sim-replay [--fixtures <dir>]` |
| 101 | a check panicked on its assertion, or the fixtures directory is missing |

### Library

| Item | Use |
|---|---|
| `Sim` | The event loop. `Sim::new(seed)` prints `sim seed: <seed>` before anything else happens. |
| `Rng` | The seeded generator (`next_u64`, `unit`, `normal`, `range`). `Sim::rng` is the one every decision draws from. |
| `actor_command(prog, now)` | A `std::process::Command` whose environment carries the virtual time (`spira_config::vtime::actor_env`, which sets `SPIRA_NOW`). |
| `doubles::Doubles` | An effect runner made of named closures; see "Effect doubles" below. |
| `doubles::service()` | The quiet world: every effect of every service task answers `{}`. |
| `doubles::for_tasks(names)` | The quiet world for the named tasks only. |
| `doubles::TASK_EFFECTS`, `SHARED_EFFECTS` | The effect names each service task declares, by task. |
| `units::with_units(doubles, units)` | Routes the unit effects (`unit.start`, `unit.stop`, ...) to a `runtime::units::ScriptedUnits`. |
| `units::parse_timer`, `parse_span`, `timer_target`, `require_oneshot`, `Schedule::fire_times` | Read a systemd timer and service text into a schedule of virtual fire times. |
| `actors::parse_specs` | Reads `actors.toml`. |
| `fit::Durations`, `fit::Series` | Reads `durations.toml`; `Series::sample_ms` draws one duration. |
| `replay::{Replay, ReplayWorld, Store, ScriptedOwner, Slice, load}` | The replay of a captured slice. |
| `replay::checks` | The whole-slice checks `sim-replay` runs. |

The main `Sim` methods:

| Method | Effect |
|---|---|
| `add_actor(name, staged, f)` | Registers an actor: a closure from the world and the generator to an `Outcome` (writes and a duration). |
| `add_scenario(name, f)` | Registers a step: a closure that receives `&mut Sim`. |
| `add_workflow(registration)` | Adds a runtime handler registration; must happen before the first workflow event. |
| `set_effects(runner)` | Sets the runner that answers in-process effects; must happen before the first workflow event. |
| `schedule_due(at, actor)`, `schedule_step(at, name)`, `schedule(at, kind)` | Queues an event at a virtual time (milliseconds). |
| `boot_workflow(at, stream, tag, body)` | Hands an event to a stream's handlers without journaling it, as the service boots its timers. |
| `submit(at, id, stream, tag, body)` | Submits a journaled event to a stream. |
| `step()`, `run()`, `run_until(limit)` | Runs one event, all events, or all events up to a time. |
| `read(key)`, `is_running(actor)` | The world as a concurrent reader sees it. |
| `trace_signature()`, `workflow_trace()`, `workflow_projection()`, `effects_run()` | What the run did. |

### Data files

| File | Format | Read by |
|---|---|---|
| `actors.toml` | `[[actor]]` tables: `name`, `command`, `timer`, `duration`, `staged`, `sim_only` | `actors::parse_specs`, for a world scenario's `real_actors` |
| `units/*.timer`, `units/*.service` | systemd unit text, never installed | `units::parse_timer` and friends |
| `durations.toml` | `[series."<name>"]` tables: `n`, `mu`, `sigma`, `min`, `max` (log-normal, seconds) | `fit::Durations::parse` |
| `fixtures/replay/<slice>/*.ndjson` | one typed JSON record per line; seven files per slice | `replay::load` |
| `fixtures/replay/landed-20d.tsv` | per-day landing counts | a test here and a test in `spira-lc` |
| `coverage-scope.toml` | `[[scope]]` tables naming functions of `replay.rs` | no reader found in code |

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
| `Complete(actor)` | the loop, at `now + duration` | Marks the actor idle, publishes its staged writes, and completes any workflow effect it ran for. |
| `Step(name)` | `schedule_step` | Calls the registered closure with the simulator itself. |
| `Start(payload)` | `boot_workflow` | Starts an unjournaled event on a workflow stream. |
| `Submit(payload)` | `submit` | Submits a journaled event to a workflow stream. |
| `Tick` | the loop, at the engine's next timer time | Nothing itself; it gives the engine a turn. |
| `Fault` | `schedule` directly | Nothing; no code in the tree schedules one. |

### Actors

An actor is one pass of some periodic job. When its `Due` event runs and the actor is idle, the closure is called
with the world and the generator and returns the keys it writes and how long the pass takes. The loop schedules
the matching `Complete` that far ahead. A `Due` that arrives while the actor is still running is not run: it is
traced with `coalesced = true`, which is how a timer that elapses during a pass behaves.

An actor is registered either staged or not. A staged actor's writes are held back and enter the world at its
`Complete`; an unstaged actor's writes are visible at once. `read` therefore shows a concurrent reader exactly
what a real one would see part-way through another actor's pass.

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

`TASK_EFFECTS` lists, for every task of the service, the effect names its row declares. The list is written out
here by hand, not read from the service's table, on purpose: a test in `spira-runtime` compares the two as sets
and fails when a task gains an effect the simulator cannot answer. `service()` builds the quiet world from the
list: every effect succeeds with `{}`, so an act does nothing and an observe whose snapshot needs fields reads
as no answer and its task stays idle. A scenario replaces only the doubles it cares about.

### Timers and durations

`units::parse_timer` reads the `[Timer]` section of a unit's text: `OnBootSec`, `OnStartupSec` and `OnActiveSec`
give the first fire time, `OnUnitActiveSec` the interval, `OnCalendar` a calendar (parsed by
`runtime::calendar`), `RandomizedDelaySec` and `AccuracySec` the jitter bounds. `Schedule::fire_times` lists the
fire times inside a horizon and adds to each a random delay and an accuracy jitter drawn from the seeded
generator. `require_oneshot` insists the service a timer starts is `Type=oneshot`, since an actor is one pass.

`fit::Series` is a log-normal model of a duration in seconds, clamped to the observed minimum and maximum.
`sample_ms` draws from it with the seeded generator.

`actors::parse_specs` accepts only actors marked `sim_only`: their units live under `sim/units`, which nothing
installs. The one actor the tree declares is the forge batcher's pass. A job the service runs as a task is
simulated through its real registration and doubles, never as an actor process.

### Replay of a captured slice

A slice is a directory of seven NDJSON files recorded from the harness's own history: round state changes,
lifecycle transitions, certification passes, red attributions, landings, stops, and alarm attempts. Repository
names, bead ids and commit ids in them are anonymised. `replay::load` types every line (unknown fields are
refused) and orders the records by their stamp; lines of the same second keep a fixed file order.

`Replay` puts a slice on a `Sim`. Each record is applied at its recorded time to a `ReplayWorld`, a typed
summary of the day so far: open rounds, each repository's latest round, bead states, pauses and halts, counters,
and the list of typed events (`spira_lc::goodput::LoopEvent`) that goodput is computed from. Three kinds of hook
run over the slice's window:

| Hook | Registered with | Runs |
|---|---|---|
| publisher | `register_publisher(name, period_ms, f)` | every period from the window's start; reads the world and writes sections to the store |
| owner | `register_owner(ScriptedOwner)` | at each pass; acknowledges pending intents on its section as applied, refused, or not at all |
| pass | `register_pass(f)` | every 60 virtual seconds, one millisecond after the minute, after the owners; reads the store |

The store is the state-store contract's in-memory backend on the replay's clock, reached only through
`spira_lc::sections::run`, the same code the `spira-lc` section, intent and lock verbs run. No hook changes the
replayed world: an acknowledged intent is only an acknowledgement, and what happens next is what the record
says happened.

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
| an effect with no double | the effect fails with `no runner for effect <name>`; the handler sees a failed effect | add a double, or start from `doubles::service()` |
| `Doubles::for_tasks` with an unknown task | `the simulator has no doubles for task <name>` | add the task's row to `TASK_EFFECTS` |
| a task gains an effect not listed in `TASK_EFFECTS` | the comparing test in `spira-runtime` fails and prints the list to paste | update the list |
| `parse_timer` on a timer that never fires, uses `OnUnitInactiveSec`, or has `OnUnitActiveSec=0` | `Err` naming the reason | fix the unit text |
| `actors::parse_specs` on an actor without `sim_only = true`, or an empty file | `Err` naming the actor | simulate the job as a task with doubles |
| `replay::load` on a line that does not fit its record type or stamp | `Err("<file>:<line>: <reason>")` | re-capture the fixture; fixtures are not edited by hand |
| `Replay::from_dir` with an empty window | `Err("the window ... is empty")` | pass start before end |
| `replay::fixtures_root` with no fixtures directory | `Err("<dir>: no captured fixtures — pass --fixtures <dir>")` | name the directory with `--fixtures` |

## How it is tested

Unit tests in `src/` cover seeded tie order, staged writes, the virtual-time environment, the unit doubles and
the fixtures root.

The integration tests need the `integration` feature. `tests/it/` is one test binary:

| Module | What it holds |
|---|---|
| `runtime_tasks` | The service's whole task table booted as the service boots it and run for virtual hours on the quiet world: the same seed gives the same journal and the same effects in the same order, and no process is spawned (a `CountingProc` that refuses every spawn counts them). |
| `whole_loop` | A bead filed, claimed, submitted, screened, cut into a round, certified and landed on the service's real registrations, with doubles that answer from an in-memory lifecycle store driven by `lifecycle::bead::apply`. It also kills the scheduler at chosen points (a `FaultyJournal`), restarts it over the surviving journal, store and units, and requires the result to equal the uninterrupted run. |
| `fixture_schema` | Every fixture line parses into a closed shape with anonymised ids. |
| `actors` | Timer refusals, and that every actor is `sim_only` with its units in the tree. |
| `replay` | The whole-slice check, marked ignored because it costs seconds, plus a test that every check has such a test. |
| `profile_tasks` | An ignored diagnostic that counts journal events and handler time per stream. |

`tests/git_idle.rs`, `git_idle_sub_hour.rs` and `git_idle_reaper.rs` are separate binaries because each rewrites
`PATH`. They run the service's registrations on a `Sim` with the real effect implementations behind chosen
doubles and a logging `git` wrapper first on `PATH`, and assert that an idle virtual hour starts no `git` and
that a moved ref wakes only the reads that depend on it. `tests/goodput_fixture.rs` computes goodput directly
over the captured slices.

Not covered: `EventKind::Fault` (never scheduled), `ScriptedOwner` and `register_owner` (no test or check
registers one), and the whole-slice replay check in any tier that skips ignored tests.
