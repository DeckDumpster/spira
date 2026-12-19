# spira-sim

`spira-sim` is the simulator's command line, `sim`. It plays a scenario file in-process: a loop world drives
the service's own task registrations with every effect a double, and a call world drives the scheduler's
decision of which runes to call. It starts no harness program and touches no store of the harness. It calls the
event loop's doubles in the [`sim`](../../sim/README.md) crate and the runtime's virtual driver. It is called
by an operator or test at the shell.

The package name is `spira-sim` and its library is `spira_sim`. The package named `sim` is the separate crate
at the repository root; this crate depends on it.

## Interface

### Program

| Verb | What it does |
|---|---|
| `sim run <scenario or name> [--seed N] [--keep]` | Runs a scenario. A bare name is looked up under `sim/scenarios/` of the harness home. |

Anything else prints the usage. Exit codes: 0 on success, 2 for a usage error (an unknown verb or flag, or a
scenario that names no driver), 1 otherwise.

The program refuses to run a loop world while a production locator is set (`SPIRA_LC_PASSWORD_FILE`,
`SPIRA_LC_SOCKET`, `SPIRA_RUN`, `SPIRA_DB`, `SPIRA_TOML`).

### Scenario files

`sim run` reads a TOML file and picks a driver from its `driver` key.

| `driver` | Kind | Runs |
|---|---|---|
| `"loop"` | loop world | the service's task registrations in-process, every effect a double |
| `"calls"` | call world | the scheduler's decision of which runes to call, pass by pass, in-process |

Shipped scenarios are in `scenarios/`: `happy-path`, `test-registry-flip` (loop worlds), `bound-classes` and
`freed-slot-by-rank` (call worlds).

Keys of a loop world (`loopworld::Script`):

| Key | Meaning |
|---|---|
| `id` | The test id the scenario program lists the file under; without one the file is not a test. A call world takes it too. |
| `until` | Virtual milliseconds at which the run stops. Required. |
| `goal` | `<bead>:<STATE>` the run must end in. |
| `publish` | The repository publishes by pull request; the run must open one at the last landing's head. |
| `[[bead]]` | `id`, `at`, `priority`, `file` (what its change touches), `blocks`, `repo` (the home repository when absent), `certified` (filed already CERTIFIED at its tip), `labels` (what a bias's `label:` rule reads), `fake` (the fake that runs its builder sessions, below; `good` when absent; a class of the session lake plays that class's moves in the first session, `src/classes.rs`), `settle` (`superseded`, `reopened`, `closed-no-branch` or the residue rule's name: how the item is settled when its first session ends) and `settle_at_claim` (settled when that session is claimed instead), `carries` (the beads whose commits its branch carries). |
| `[[repo]]` | A repository besides the home one: `name`, `lands` (`"local"` or `"forge"`), `expects_batch` (the run must see a batch asked for, holding every bead the scenario files in it; forge only). |
| `max_concurrent` | How many sessions of the rune may run at once. |
| `stopped_until` | Until when the repository's rounds lane is stopped. |
| `[[verdict]]` | A pass or red written by a gate outside the loop at a time. |
| `[[flip]]` | A test red on a round's combined tree and green on each member alone. |
| `[[lift]]` | A disabled test whose owner's fix lands in the round. |
| `[[bias]]` | The operator's bias from a time: `at` and `rules` as `bias set` takes them; none clears it. The dwarf double claims by `spira-claim`'s own sort under it. |
| `[[claim]]` | A claim the run must have made, in order: `bead` and, optionally, `at_slot_free` (it came at the instant the claim before it ended its session, whatever that instant was). Nothing listed checks nothing. |
| `[[answer]]` | The operator answers the question `bead` holds, at `at`. |
| `answer_asks_after` | The operator answers each question a session asks this many virtual ms after it is asked. |
| `[[amendment]]` | The operator amends `bead` at `at` (`id`, `text`); a live session hears it through the world's messages. |
| `[[expect]]` | What the run must show of `bead`: a `refusal` some submit met, a session judged with `note` (a `NoteKey`), the number of `sessions` that claimed it, its `unacked` amendments, and its `hold` at the end (`none` for no hold). With `class` (a name of the session lake's) and `drawn_from` (its sessions as `job/attempt`): the bead's first session classes as that, read from its saga as the lake reads one, and every saga of the bead keeps the saga contract. |
| `[[look]]` | A read of the test registry's held rows that must list exactly the given rows. |
| `settings` | Service settings laid over the defaults. |
| `chance` | Failures drawn from the run's seed, all over before the last forty virtual minutes. |
| `[[fail]]` | One exact failure: `failure` (`step-ends-badly`, `no-answer`, `refused`, `answer-lost`, `late-answer`, `twice` or `restart`), `at` (virtual ms) and `on`: the effect asked, the unit's task started or the topic published, the first at or after `at`. A restart names nothing. |

Keys of a call world (`callworld::Script`): `max_dwarves`, `max_live`, `[rune.<name>]` overrides, and `[[pass]]`
tables with `starts`, `exits`, `ready`, `priority` (a rank per rune; none is unread), `limits`, `expect_calls` and `expect_bound`.

## State it owns

A loop world writes one run directory, `$TMPDIR/sim-run-<pid>-<seed>`: the marker `.sim-world`, the scenario
as `scenario.toml`, and `exec.log`, one line per effect in virtual-time order. A passing run removes it unless
`--keep` is given; `rundir::down` removes only a directory that carries the marker.

## How it works

### Loop worlds

`loopworld::run` opens the runtime `Engine` over an in-memory journal with every registration of the service,
boots each task as the service does, and runs a `VirtualDriver` until `until`. Every effect is answered by a
double: the base is `quiet_service()`, the unit effects go to a `ScriptedUnits` manager whose unit ends
return through the service's own `unit.ran` source, and the doubles for the call, screening, batching and
publishing tasks answer from one in-memory lifecycle store.

Each task is given the causes it declares, from its own registration and no list of tasks: the
messages on its topics, the end of each unit it names and each forge kind once, its files once and again whenever the
world's rows move, the store's first load, and its period or backstop by letting virtual time run past the
`until` when a task waits on nothing else. A task that declares no cause is given the engine's boot tick.
`Run::missed` fails the run, naming them, for a task no declared cause began a turn for, a hosted program
that answered a request from no default of its own (its `program.json` declares the answers), a turn that
could not read a fact it was given, and a declared fact the world could not answer. The state a scenario's
goal is judged on is the world at `until`.

The world's message table (`messages::Table`) stands where the broker does. The lifecycle machine publishes
on it what the store bridge publishes for the same commit (`bead/<id>/state` and `bead/<id>/sessions`
retained, `rework/<repo>/<item>` not), and a double may publish on it through `Lc::messages`. A message
reaches the event queue at the virtual time it was published, in its publisher's order; the seed orders one
publisher against another. A declared topic the world publishes nothing on is given one empty `{}` message at
the start, and `sim run` lists it as `not published by the world`.

The scheduler's facts come from the same world (`storefacts::WorldFacts`). Each store read a task declares is
answered by its call, not by the task that declares it, with the fields and the filtering the store's own call
gives. Each modelled call is one file under `src/calls/`, holding its answer and the tests that pin it; `build.rs`
lists the files, so a call is modelled by adding its file and changed by editing only that file, and the
directory is the list of what the world answers. Published facts still come
from the doubles of the source programs. A call the world does not model is refused, never answered as empty. The
repositories every task sees are the scenario's (`[[repo]]` and the home one), and nothing in the world reads the
process's configuration for them.

That store's rows move only through `lifecycle::bead::apply`, so a move the real store would refuse is refused
here and recorded. A builder session is run by a fake (below); the round's corpus pass and its certify leg are scripted units with
fixed virtual durations.

Each builder session is judged by the `dwarf` crate's own code (`src/judge.rs`): the heartbeat is beaten every
30 virtual seconds over the session's saga and command, and at its end the outcome, the disposition and the
account's refusal are read from the same saga. The verdicts are in `Run::judged`.

Every builder session is run by a fake agent (the bead's `fake`, `good` when it names none) (`src/fakes.rs`): given what has happened and what Spira just said,
it makes its next move every five virtual seconds. Its `work` calls go through the lifecycle machine
(`src/sitting.rs`): a submit is applied or refused, `work ask` holds the item on an ask and releases the
session, `work ack` answers an amendment the world told it through its messages
(`bead/<id>/amendment`, to a subscriber named for the session). A branch records whose commits it carries; a
submit of a branch carrying an ejected sibling's commits is refused naming it, and rebasing off the sibling
clears it. The session ends when its fake ends it or when the judges' verdict does (the silence lapse), and
the item is released unless it was submitted. The fakes are `good`, `stubborn`, `quitter`, `asker`, `deaf`,
`slow` (works as `good` does, then stays in its session a while longer), `silent`, `dying`, `broke-first`, `broke-last`, `babbler`, `late` and `wanderer`; `Recorded` plays a saga file and hands
over to another fake, and is built by a test. `wanderer` (`src/wanderer.rs`) picks each move by the run's seed and its item's key from every move the
contract lets a builder make, and waits between moves as the sessions it was measured on did (the table and where
it came from are beside the code). When a scenario has one, the run is also judged on the promises
(`src/promises.rs`): every item lands or waits with a cause, no session outlives its item, no item is blamed or
charged for its tool's fault, two sessions never hold one item, every question is open or answered. A broken
one fails the run as `seed <N>: promise broken: <promise>: <detail>`, and `sim run <scenario> --seed <N>` plays
it again. `scenarios/ten-wanderers.toml` runs ten at once.

The world answers `list-asks --state OPEN` with one ask for each
bead held on an ask.

The test registry (`registryworld`) is the real registry file and verbs under a directory of
the run's own. A `CountingProc` that refuses every spawn is planted behind an effect so the run can prove no
process started.

A forge repository's batch is settled as the world plays it: its pull request merges `MERGE_MS` after the batch opens
and the queue's settling leg (`queue.step.reconcile`) is a unit that lands the batch's members when it ends well.
A leg started under `chance` or a `[[fail]]` may end badly or be killed, and then it lands nothing.

When a run lasts at least `QUIET_MS` it is checked against what Spira promises (`src/afterwards.rs`), and a run that
breaks one fails naming it and its seed:

| Promise | Judged |
|---|---|
| finished work lands, or waits with a cause someone was told | where the world fails |
| nothing lands twice, and nothing that landed is lost | always |
| no item is blamed, sent back or charged for a failure not its own | always |
| whoever is told is told once, not once for every retry | always |
| nothing keeps retrying after the work is done | always |

The run fails if any process was spawned, any effect had no double, a declared fact was not answered, the goal
row is not in its state, a scripted flip, lift or look was not seen, a repository that expects a batch saw none
asked for, or `publish` is set and no pull request was opened at the last landing's head.

### Call worlds

`callworld::run` plays the call decision over the rune files of the harness home. Each pass states which
sessions started and exited and what is ready, and the run compares the runes actually called and the bound
resource line with `expect_calls` and `expect_bound`.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| an unknown verb or flag | the usage | use `sim run` |
| a scenario with no `loop` or `calls` driver | `usage: <path>: a scenario names its driver, driver = "loop" or driver = "calls"` | name a driver |
| a production locator is set | `refusing to run a scenario while a production locator is set: ...` with the `env -u` words | unset them |
| a scenario that fails to parse | `loop scenario: ...` or `call scenario: ...` naming the key | fix the file |
| a loop world misses its goal or expectations | `seed <N>: <why>` | read the kept `exec.log` |
| a task declares a store call the world does not model | `seed <N>: <task>: the fact <fact> is not answered by the world: <why>` | model the call in a file of its own under `src/calls/`, or stop declaring it |

When a loop run fails, or `--keep` is given, the run directory is kept and its path is printed as
`sim: run directory kept at <dir>`. A seed not given on the command line is taken from the clock and printed;
`sim run <scenario> --seed <N>` repeats the run.

## How it is tested

Unit tests in `src/` cover scenario lookup, the production-locator refusal, the marker guard on removing a run
directory, the fixture settings, and the source of facts (a task whose call the world does not model fails the
run; two tasks declaring one call are given one answer; no place names a task). Each call's own tests sit in its
file under `src/calls/`.

`tests/scenarios.rs` is the simulation's one test program, behind the `integration` feature, with no
harness of its own (`testkit::scenarios` speaks nextest's protocol). Its list is read from the scenario files
under `scenarios/` when it starts: a file with a top-level `id = "t…"` is one test, listed as
`<path without .toml, / as ::>::<id>`, and a file without one is only for `sim run`. Each test runs in its own
process. A scenario names a `driver`, and the program plays it with the built `sim run <file>` under an explicit
minimal environment, and a passing loop scenario's output must hold neither `has no source of facts` nor
`SPIRA_TOML is not set`; or it names a `check`, a function compiled into the program, for what a driver cannot
assert. Adding or editing a scenario compiles nothing. The program depends on `testkit` alone.

Three checks (`tests/support/failures.rs`) hold the failures to account: each of the seven can be asked for by a
`[[fail]]` at an exact moment and is seen to happen once; seeds 1 to 12 of `failures-forge` and `failures-local`
meet every failure by chance and keep every promise, except the seeds listed there as found (each breaks a promise
on today's code, and a check fails when one of them stops, so it is dropped when its mistake is fixed); and one
seed played twice gives the same journal, effects, store history and notices. `src/afterwards.rs` tests each promise
against a calm run altered to break it. A fault put back in the code a promise guards is found by new seeds of these
scenarios without a script aimed at it.

Every local round of the harness's own repository plays new seeds of these two scenarios before it lands, and a failure the base shares is filed as a job instead of stopping the round ([batcher-cut](../../batcher-cut/README.md)).
