# Simulator

The simulator runs the harness's loop (a bead is filed, a dwarf claims and submits it, the submission is
screened, cut into a round, certified and landed) under virtual time, with every choice the simulator itself
makes drawn from one seed. Virtual time is a counter of milliseconds that jumps from one event to the next, so
an hour of the loop costs only the work done in it, and a run can be repeated exactly by giving the same seed
again. The group is two crates: `sim`, the event loop and the effect doubles, and `spira-sim`, the command line
and the scenario formats.

## Members

| Crate | Path | What it is | Document |
|---|---|---|---|
| `sim` | `sim/` | The seeded virtual-time event loop, the effect doubles for every service task, and the replay of captured history slices. Builds `sim-replay`. | [sim/README.md](../../sim/README.md) |
| `spira-sim` | `spira/sim/` | The `sim` program: runs loop-world and call-world scenarios in-process. | [spira/sim/README.md](../../spira/sim/README.md) |

The names cross: the package called `sim` is a library with one small program, and the program called `sim` is
built by the package called `spira-sim`. `spira-sim` depends on `sim`; nothing in `sim` depends on `spira-sim`.

## What is simulated and what is real

There are two ways to run a scenario, and both run in one process.

| | Loop world | Call world |
|---|---|---|
| Selected by | `driver = "loop"` | `driver = "calls"` |
| Clock | virtual, shared with the engine | none; a sequence of passes |
| Scheduling of work | real: the service's own task registrations and handlers decide | real: the service's own call decision |
| Effects (the things tasks do) | simulated: every effect is a double | none |
| Lifecycle store | simulated: in-memory rows moved only by the real state machine `lifecycle::bead::apply` | none |
| Git | none; tips are synthetic ids | none |
| Forge | doubles of the publish task | none |
| Round VM and suites | scripted units with fixed virtual durations | none |
| Dwarf sessions | scripted units | counts per rune |
| Test registry | real, on a file of the run's own | none |
| Processes spawned | none, and the run fails if one is | none |

In both modes the things the simulator decides are a function of the seed. A unit of the loop that the service
runs as a task is always simulated through its real registration with doubles.

## Main flow

### A loop world

1. `sim run <scenario>` reads the file, sees `driver = "loop"`, picks a seed (from `--seed`, else the clock) and
   prints `sim seed: <seed>`.
2. `spira_sim::loopworld` builds an in-memory lifecycle store with the scenario's beads due at their times, a
   `ScriptedUnits` manager, and the doubles: `sim::doubles::service()` as the base, the unit effects routed to
   the scripted manager by `sim::units::with_units`, and doubles for the call, screening, batching and
   publishing tasks that answer from the store.
3. It opens the runtime `Engine` over an in-memory journal with `spira_runtime::registrations` and the seed,
   boots every task as the service does, registers the service's own source of unit-ended events over the
   scripted manager, and runs a `VirtualDriver` to the scenario's `until`.
4. The handlers ask for effects; the driver hands each to the doubles. A double that stands for a store write
   applies the event through `lifecycle::bead::apply`, so a write the real store would refuse is refused.
5. The result is compared with the scenario: the goal row's state, any scripted registry behaviour, a publish
   pull request if asked for, no effect left unanswered and no process spawned.

## How scenarios are written

A scenario is a TOML file. Shipped ones live in `spira/sim/scenarios/`, and `sim run <name>` finds one there by
bare name; `sim run <path>` takes any file.

A loop world states `until` and a `goal`, then `[[bead]]` tables (when it is filed, its priority, the file its
change touches, when in a session the dwarf submits) and optional `[[verdict]]`, `[[flip]]`, `[[lift]]` and
`[[look]]` tables that script a gate outside the loop, tests that go red in a round, and reads of the operations
pane. Unknown keys are refused.

A call world states the limits on live sessions and a list of `[[pass]]` tables, each with what started, exited
and is ready, and what the pass must call.

The full key tables are in [spira/sim/README.md](../../spira/sim/README.md).

Tests may also write a scenario in Rust. The loop-world tests construct a `loopworld::Script` and lay extra
doubles over the standard ones with `loopworld::run_with`; the tests in `sim/tests/it` build their doubles and
scripts directly on `sim::Sim` or the `VirtualDriver`.

## How scenarios are replayed

"Replay" names two different things in this group.

| What | Command or entry | Input | Result |
|---|---|---|---|
| Repeat a run | `sim run <scenario> --seed <N>` | the scenario and the seed | the same event sequence; for a loop world, the same journal |
| Replay captured history | `sim-replay`, `sim::replay::Replay` | NDJSON slices under `sim/fixtures/replay/` | the recorded day applied at its recorded times; sections published and read back through the lifecycle section verbs |

The first is about a simulated run. The second is a separate facility in the `sim` crate: it puts a slice of
the harness's own recorded history on the virtual clock and asks what a reader of the published sections would
have seen. Nothing in that replay changes the recorded events.

## How the simulated ports are used

The [`ports`](../../ports/README.md) crate defines the `Clock`, `Proc`, `Rng`, `Fs` and `Net` ports, each with a
real and a simulated implementation; `runtime::ports` re-exports them. The simulator uses these:

| Port implementation | Used by | For |
|---|---|---|
| `VirtualClock` | `sim::Sim`, `sim::replay`, `loopworld`, the `sim` tests | The one clock of a run. The event loop advances it to each event's time; the engine, the scripted unit manager and the in-memory state store all read the same instance, so a timer, a unit's end and a lock expiry agree on what time it is. |
| `CountingProc::refusing()` | `loopworld`, `sim/tests/it` | Proof that an in-process run starts no process. It refuses every spawn and counts the attempts; a test plants one effect that tries to fork, to show the count would see it. |
| `SeededRng` | `registryworld` | The generator handed to the test registry's verbs. |
| `WallClock` | the git-idle tests | The clock of the scripted unit manager in tests that run real effect implementations. |

The simulator does not use the simulated filesystem (`SimFs`) or network (`SimNet`). Its own generator is
`sim::Rng`, not the port's `SeededRng`; the engine and scheduler are seeded with the same number.

The runtime pieces built on those ports that the simulator relies on are `runtime::scheduler::Scheduler` (the
event queue with seeded tie-breaks), `runtime::host::VirtualDriver` (runs the engine against an effect runner
on a virtual clock), `runtime::MemJournal` and `FaultyJournal` (the journal, and one that fails on request, for
crash tests), and `runtime::units::ScriptedUnits` (a unit manager whose units end at scripted virtual times).

## What a failing seed gives you

The seed is printed first, before any event, and again in every failure line.

For a loop world the failure is one line: `seed <N>: <why>`, where the reason names the unmet goal with the
row's actual state, the effect that had no double, the count of spawned processes, or the registry or publish
expectation that was missed. The run directory `$TMPDIR/sim-run-<pid>-<seed>` is kept, holding the scenario
and an `exec.log` with one line per effect in virtual-time order. The loop-world tests print more on failure:
the store's history, its refusals, the rounds opened and landed, and the events on the loop's own streams.

`sim run <scenario> --seed <N>` repeats the run.

## How the simulator is run in the gate

The simulator has no gate step of its own in `gate.steps`. It runs as ordinary Rust tests of the two crates.

The gate composes its Rust test runs itself; they are not a step of `gate.steps`, whose last step covers
shell suites only. When a change touches `sim` or `spira-sim` (or a crate they depend on), the gate's unit
composition selects those crates, builds their test binaries and runs them with `cargo nextest` and
`--features integration` inside the test sandbox: first the unit tier (library and binary targets), then the
integration tier (the `tests/` targets), one process per test under a per-test deadline. See
[gate](../../gate/README.md). A round runs the same two tiers over the whole workspace. The workspace
profile compiles both simulator crates and the crates the replay drives at optimisation level 2 so these tests fit their deadlines.

What that covers:

- the event loop's determinism and staged writes;
- the whole task table of the service run for virtual hours on the quiet world, deterministic and spawning
  nothing;
- the whole loop on the service's registrations, including scheduler crashes at chosen store writes and the
  restart that follows;
- every loop-world property test in `spira/sim/tests/it/loop_*.rs`;
- the shipped scenarios, each run by a test;
- that `sim::doubles::TASK_EFFECTS` matches the service's task table (a test in `spira-runtime`).

What it does not run:

- the whole-slice replay check. Its test is marked ignored, and `sim-replay`, the program meant to run it
  optimised, is listed among the release's tools but is called by no gate step, suite or workflow.

The test environment has a `sim` lane: a suite whose header names it runs in a separate container with its own
process and memory limits. No suite file in the tree carries that header.

## Contracts with other groups

What the simulator needs:

| From | What |
|---|---|
| [Runtime](runtime.md) | The scheduler, engine, journal, virtual driver, scripted unit manager and the `EffectRunner` trait. The simulator is a second host for the same engine the service runs. |
| [Runtime tasks](runtime-tasks.md) | `spira_runtime::registrations`, `tasks::all()`, `tasks::boots()`, each task's effect-name constants and probe types, and the scripted unit-ended source. Every task's effects must be named in `sim::doubles::TASK_EFFECTS`. |
| [Foundations](foundations.md) | The `ports` crate's virtual clock and counting process port; `testkit` and the test-id macros in tests. |
| [Lifecycle](lifecycle.md) | `lifecycle::bead::apply` as the only way a simulated row moves; `spira-lc`'s section verbs for the replay. |
| [Stores](stores.md) | The state-store contract's in-memory backend for the replay. |
| [Configuration and releases](configuration-and-releases.md) | The complete fixture configuration a loop world's settings start from. |
| [Gates and tests](gates-and-tests.md) | The test registry's verbs. |
| [Rounds and landing](rounds-and-landing.md) | `batcher-cut`'s flip and lift handling, called directly by the loop world. |
| [Cockpit](cockpit.md) | The operations pane's queue section, which a loop world's looks read. |

What the simulator offers:

| To | What |
|---|---|
| [Runtime tasks](runtime-tasks.md) | A place to test a task's handler under virtual time with no process, and the rule that a new effect needs a double before it lands. |
