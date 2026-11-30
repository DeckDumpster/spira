# spira-sim

`spira-sim` is the simulator's command line and its scratch world. A world is a directory that holds everything
a run of the harness needs and nothing of the operator's: its own release, repositories, configuration, bead
store, lifecycle service, message broker and stand-ins for the forge, the round VM and the unit launcher. The
crate exists so that a scenario can drive real harness programs, or the service's real task handlers, to a
stated goal from one seed without touching a production store. It builds two programs, `sim` and `sim-agent`.
It calls the event loop in the [`sim`](../../sim/README.md) crate, the runtime's virtual driver, and release
tools (`spira-lc`, `spira-claim`, `work`, `testenv`, `dwarf`, `queue`, `gate`) by name. It is called by an
operator or test at the shell, and by the [`dwarf`](../../dwarf/README.md) crate, which builds a world for each
session of the `pilgrim` rune.

The package name is `spira-sim` and its library is `spira_sim`. The package named `sim` is the separate crate
at the repository root; this crate depends on it.

## Interface

### Programs

`sim` dispatches on its first argument. It also dispatches on the name it was invoked under, because a world
links the same binary under the names of the tools it stands in for.

| Verb | What it does |
|---|---|
| `sim world up <dir> [--tree <rev>] [--pilgrim] [--repo <name>:<mode>[:<trunk>]]...` | Builds a world in an empty directory from the harness checkout in the current directory. |
| `sim world down <dir>` | Stops the world's processes, removes its database fixture and deletes the directory. |
| `sim world exec <dir> <shell command>` | Runs a command under the world's environment and `PATH`; exits with the command's own code. |
| `sim world seed [--tree <rev>]` | Builds the cached seed repository for a tree ahead of time. |
| `sim world fixture <tree root> <dir>` | Makes a one-commit repository from the tracked files of a working tree. |
| `sim world land <dir> <bead>` | In a pilgrim world, lands branch `spira/<bead>` as a round of one member and prints the report. |
| `sim run <scenario or name> [--seed N] [--world <dir>] [--keep] [--repo ...]...` | Runs a scenario. A bare name is looked up under `sim/scenarios/` of the harness home. |
| `sim step <dir> [--until <vtime> or bead:<bead>:<STATE>]` | Advances a kept world's recorded run by one event, or up to a stop. |
| `sim replay <dir> --seed N` | Re-derives a kept world's event sequence from a seed and reports the first difference. |
| `sim probe <dir>` | Prints one JSON row per bead: lifecycle state, tips and whether the branch is on the landing ref. |
| `sim proc-summary <world or proc-trace.log>` | Summarises a process trace per program, costliest first. |
| `sim gh <gh arguments>` | The stand-in forge; answers only when `SIM_GH_DIR` is set. |
| `sim ghctl <state-dir> <verb> ...` | Changes the stand-in forge's state: what a real forge does on its own. |
| `sim round-vm run <tree> --results-dir <dir>` | The stand-in round VM; its verdict is read from `<world>/gate-verdict`. |
| `sim call <systemd-run argv ending in: dwarf --home H <rune>>` | The world's dwarf launcher. |
| `sim launch <systemd-run argv, or --user is-active <unit>>` | The world's transient-unit launcher. |
| `sim ci run <workflow.yml> <job> --sha <sha> --workspace <dir> [--skip <step>]... [--path <dir>]... [--env K=V]...` | Runs the `run:` steps of one workflow job against the stand-in forge. |
| `sim control-stub <socket> <phase-file> <seconds>` | Serves a runtime control socket that answers every request with success. Not in the usage text. |

Names `sim` answers to when invoked through a link:

| Invoked as | Behaves as |
|---|---|
| `gh`, `round-vm`, `cargo` | `sim gh`, `sim round-vm`, `sim cargo` (the `cargo` form copies a prebuilt binary where a build would put it) |
| `sim-call` | `sim call` |
| `sim-launch` | `sim launch` |
| `unit-ensure`, `target-reap`, `spira-lint` | nothing; exits 0 |

Exit codes of `sim`: 0 on success, 2 when the error is a usage error, 1 otherwise. `sim gh`, `sim round-vm` and
`sim world exec` exit with the code of what they stand in for or ran.

`sim-agent` is the stand-in for the coding agent a dwarf launches. It reads the prompt on standard input,
records what it was launched with, plays the scripted steps for the bead named by `BEAD_ID`, and prints one
success result line. With no `BEAD_ID` it does nothing and succeeds.

### Environment it reads

| Variable | Meaning |
|---|---|
| `SPIRA_SIM_RELEASE` | A prebuilt release directory (`bin/` and `spira/`) the world uses instead of building one. |
| `SPIRA_IN_TESTENV` | Set by the test environment; with it set, a world refuses to build a release. |
| `SPIRA_SIM_CACHE` | Where seed repositories and built releases are cached; default is under the temp directory. |
| `SPIRA_SIM_DUCKDB` | The `duckdb` binary used to query a trace; default `duckdb` on `PATH`. |
| `SIM_PROC_TRACE` | When set, every command a scenario runs has its process tree sampled into `proc-trace.log`. |
| `TESTDB_ROOT` | Where the world's database fixture is created; default `<world>/db`. |
| `SPIRA_RELEASE` | For `--pilgrim`, the active release the world is built from; for `sim ci`, where release binaries are. |
| `SIM_WORLD`, `SIM_GH_DIR`, `SPIRA_SIM_SCENARIO`, `SPIRA_SIM_STATE` | Set inside a world; the stand-ins refuse to answer without them. |

Configuration keys read through the config registry: `SPIRA_METRICS_GRAFANA_ADDR` and `SPIRA_METRICS_DATA`, to
decide whether a pilgrim world gets a read-only Grafana sign-in.

### What a world sets for the programs inside it

`<world>/config/sim.env` is the declared environment of every command a scenario runs. It names the world's run
directory, harness home, release, lifecycle socket, database port, stand-in forge state, probe command, and the
three seams the real programs call through:

| Variable | Points at | Stands where |
|---|---|---|
| `SPIRA_CALL` | `<world>/bin/sim-call` | `systemd-run` launching a dwarf |
| `SPIRA_LAUNCH`, `SPIRA_LAUNCH_CTL` | `<world>/bin/sim-launch` | `systemd-run` and `systemctl is-active` for a transient unit |
| `spira.gh` (in `sim.toml`) | `<world>/bin/gh` | the `gh` client |
| `spira.agent` (in `sim.toml`) | `<world>/bin/sim-dwarf-agent` | the coding agent |

### Scenario files

`sim run` reads a TOML file and picks a driver from its `driver` key.

| `driver` | Kind | Runs |
|---|---|---|
| absent | world scenario | real programs in a built world, on the `sim` event loop |
| `"loop"` | loop world | the service's task registrations in-process, every effect a double |
| `"calls"` | call world | the scheduler's decision of which runes to call, pass by pass, in-process |

Keys of a world scenario (`drive::Scenario`):

| Key | Meaning |
|---|---|
| `epoch` | The wall-clock second that virtual time zero stands for. |
| `horizon` | Virtual milliseconds up to which periodic actors are scheduled. |
| `goal`, `goal_tag` | `<bead>:<STATE>` the run must reach; optionally also a tag with this prefix. |
| `settle` | Virtual milliseconds to keep running after the goal, still held to the invariants. |
| `repos` | Extra repositories, as `--repo` writes them. |
| `[[actor]]` | `name`, `command`, `first`, `every`, `duration_min`, `duration_max`, `staged`: a shell command run periodically. |
| `real_actors` | Names from the tree's `sim/actors.toml`, scheduled from their timer units with fitted durations. |
| `[[seed]]` | A bead filed through `bead.sh` at a time: `handle`, `title`, `for` or `kind`, `repo`, `priority`, `labels`, `deps`, `body`. |
| `[[step]]` | At a time, exactly one of: `command` (shell), `file` (a bead id to file ready), or `claim` plus `script` (lines for the stub agent). |
| `[[invariant]]` | `name` and one `SELECT` whose rows are violations. |
| `[[expect]]` | `name` and one `SELECT` that must return a row by the end. |
| `real_dwarf` | The call runs the real `dwarf` with the stub agent as its agent. |
| `bead_rows` | Also read the bead store's rows into the trace. |

A `command` step may write `{bead:<handle>}` for the id a seed was filed under.

Stub agent script lines (`agent::Step`): `commit <file>`, `submit`, `submit-from-main`, `drop <file>`,
`no-progress`, `slain`, `ask <question> | <default>`, and `call`, which starts the script of the bead's next
session.

Keys of a loop world (`loopworld::Script`):

| Key | Meaning |
|---|---|
| `until` | Virtual milliseconds at which the run stops. Required. |
| `goal` | `<bead>:<STATE>` the run must end in. |
| `publish` | The repository publishes by pull request; the run must open one at the last landing's head. |
| `[[bead]]` | `id`, `at`, `priority`, `file` (what its change touches), `submits` (offsets into a session), `blocks`. |
| `max_concurrent` | How many sessions of the rune may run at once. |
| `stopped_until` | Until when the repository's rounds lane is stopped. |
| `[[verdict]]` | A pass or red written by a gate outside the loop at a time. |
| `[[flip]]` | A test red on a round's combined tree and green on each member alone. |
| `[[lift]]` | A disabled test whose owner's fix lands in the round. |
| `[[look]]` | A read of the operations pane's queue section that must list exactly the given rows. |
| `settings` | Service settings laid over the defaults. |

Keys of a call world (`callworld::Script`): `max_dwarves`, `max_live`, `[rune.<name>]` overrides, and `[[pass]]`
tables with `starts`, `exits`, `ready`, `limits`, `expect_calls` and `expect_bound`.

## State it owns

The crate writes only inside a world directory and the cache.

| Path under `<world>` | Content |
|---|---|
| `.sim-world` | Empty marker; its presence is what makes a directory a world. |
| `releases/<commit>/`, `release` | The release under test, linked file by file, with stand-ins laid over `bin/`; `release` links to it. |
| `bin/` | Links to `sim` under the stand-in names, and the `sim-dwarf-agent` launcher script. |
| `work/`, `origin.git/` | The world's own repository (named `sim`) and its bare origin. |
| `repos/<name>/work`, `repos/<name>/origin.git` | Each extra repository. |
| `config/sim.toml`, `config/lc.toml` | The world's complete configuration, and the direct-mode one its store tools use. |
| `config/sim.env`, `config/conf.env` | The declared environment, and the exported result of resolving the config once. |
| `config/suite-runner`, `config/gate-control`, `config/gate-calls` | The stub suite runner, the per-bead verdict it is told to give, and the log of its runs. |
| `home/` | The home directory of the world's processes: registry rows and mailboxes. |
| `run/` | The world's run directory: broker socket, runtime socket, `sim-units/` records, test registry, seed ids. |
| `db.fixture`, `beads-schema.sql` | The path of the Dolt fixture holding the bead store, and the schema it was built from. |
| `control.db`, `lc.sock` | The lifecycle control store and the lifecycle service's socket. |
| `*.pid`, `*.log`, `broker.program` | The recorded process ids and logs of the lifecycle service, its request runner, the broker and the runtime. |
| `gh/` | The stand-in forge's state. |
| `gate-verdict` | One line scripting the stand-in round VM: `green`, `red <suite>...`, `red-early <step>...` or `fault [why]`. |
| `agent.scenario`, `agent-state/` | The stub agent's script lines, its per-bead session counters and `briefs.jsonl`. |
| `scenario.toml`, `sim.seed` | The scenario text and seed of the recorded run. |
| `trace/*.jsonl`, `trace.duckdb` | The trace tables as JSON lines (the record), and a database rebuilt from them for queries. |
| `exec.log` | One block per command or probe: virtual time, command, exit status, wall milliseconds, output. |
| `profile.tsv`, `proc-trace.log` | Wall time per phase of building and running; sampled process trees. |

The cache directory holds `seed-<tree hash>/` repositories (at most two are kept; a seed in use is held by a
shared file lock on its `.complete` and is never pruned) and, when a release is built, `<tree hash>/`.

## How it works

### Building a world

`world::up_repos` proceeds in this order, and any failure tears the partial world down.

1. Refuse if any production locator is set, resolve where the release comes from, check that the world's socket
   paths fit a unix socket address, and require the directory to be empty.
2. Take the release: the directory `SPIRA_SIM_RELEASE` names, or a release build of the tree cached by tree hash.
3. Take the seed: the tree committed once into a repository with a bare origin and a sparse checkout, built the
   first time a tree is seen and copied (pack files hard-linked) afterwards.
4. Link the release into `releases/<commit>` and lay the stand-ins over its `bin/`: `round-vm`, `cargo`, and the
   inert tools.
5. In parallel: copy the seed into `work` and `origin.git`, replace the tree's `gate.steps` with one step that
   runs the stub suite runner, create the landing branch `local/main`, and create any extra repositories; and
   bring up a private Dolt server through `testenv testdb up` with the bead store built from the schema.
6. Write `sim.toml` from the complete fixture configuration with every path moved under the world, register
   the world's repositories in it, and write `sim.env`.
7. Create the control store, start a private `mosquitto` on a socket in the world, start `spira-lc serve` on the
   world's socket, and start `spira-lc work-run`, which runs the requests the lifecycle service records, as the
   scheduler would.

The world's own repository is registered in land mode `queue.local` unless a `--repo sim:<mode>` says otherwise.
A plain world runs no scheduler. `--pilgrim` builds the world from the active release, marks the lifecycle
service as one that lets the pilgrim file and close beads, records the release as activated, replaces the tree
with a small workspace that builds offline, files the fixture's standing bead, gives the world its own Loom
address, and starts `spira-runtime serve` with child processes as its unit backend and all but two tasks set to
observe only.

`world::down` stops the runtime, then the lifecycle service, then the broker, then removes the database fixture
and the directory. Each process is signalled only if the recorded process id still has exactly the command line
that world's process was started with.

### Running a world scenario

`sim run` builds a world (or uses `--world`), resolves the world's configuration once through the real `conf.sh`
into `conf.env`, and calls `verbs::run_scenario`, which writes `scenario.toml` and `sim.seed`, creates the trace
and calls `drive::drive`.

`drive` registers everything on one `sim::Sim` seeded with the run's seed. Each `[[actor]]` becomes an actor
whose closure runs the shell command and returns a duration drawn uniformly between its bounds. Each
`real_actors` name becomes an actor scheduled at the fire times of its timer unit, with a duration drawn from
its fitted series. Seeds and steps become scheduled steps. A command runs under `sh -c` in `<world>/work`
with the world's `PATH` (stand-ins, then the release, then the caller's), the variables of `sim.env` and
`conf.env`, and `SPIRA_NOW` set to `epoch` plus the virtual time in seconds.

After each event the driver appends an event row to the trace and takes a snapshot through the probe, unless the
event ran no command, in which case the previous snapshot is reused. The probe reads the lifecycle rows over
the world's socket, the refs of the world's repositories, tags (including the stand-in forge's), mailboxes, and
the families of files under `run/`. The run stops when the goal bead is in the goal state (and the goal tag
exists), then continues for `settle` if set; or when events run out.

At the end `trace.duckdb` is rebuilt from the JSON lines and three things are checked: the built-in invariant
views in `invariants.sql` and the scenario's own `[[invariant]]` queries return no row; the goal was reached;
and every `[[expect]]` query returns a row.

Built-in invariants:

| View | A row means |
|---|---|
| `inv_tip_matches_branch` | a submitted or certified bead whose recorded tip is not its branch tip |
| `inv_landstate_certified_needs_lifecycle` | the ledger says certified but the lifecycle does not, or the tip moved |
| `inv_landed_is_on_local_main` | a landed bead whose branch tip is not on the landing ref |
| `inv_closed_is_terminal` | a closed bead whose lifecycle state is not terminal |
| `inv_complete_has_start` | a completion with no matching start |
| `inv_actor_does_not_overlap_itself` | an actor started while a run of it was open |
| `inv_round_land_has_certificate` | a round landing logged with no verdict present |
| `inv_no_lock_held_between_events` | a lock file still held when the event ended |

### Stepping and replaying a kept world

`sim step` reloads the scenario and seed from the world, re-derives the first recorded events without running
them (their exit codes are answered from the trace) and checks that they match, then runs live from there. It
stops after one event, at a virtual time, or when a bead reaches a state.

`sim replay` re-derives the whole sequence from the given seed with recorded exit codes and no probe, and
compares it to the recorded trace on everything the simulator decides (all event fields but the exit code). It
prints `no divergence` or the first sequence number at which the two differ.

### The stand-ins

| Stand-in | Mechanism |
|---|---|
| forge (`gh`) | Keeps pull requests, workflow runs, check runs, tags and releases in `<world>/gh`. Answers `api`, `pr create/view/list/close/comment/merge`, `run list/view/cancel/rerun`, `workflow run`, `release list/view`, with `--jq` evaluated in-process by `jq.rs`. Nothing happens on its own: `ghctl` verbs (`check-run`, `run-add`, `run-complete`, `pr-merge`, `pr-close`, `pr-comment`, `pr-review`, `pr-review-comment`, `pr-mergeable`, `tag`, `release`, `clock`, `crash-after-create`) perform what a forge would do by itself. |
| round VM (`round-vm`) | Reads `gate-verdict`, links the world's release executables into `<tree>/target/release`, writes one result file per suite, and calls the release's `queue round` verbs as the real one does. A fault exits 2. |
| suite runner | A shell script: the last `gate-control` line naming the branch's bead picks `fail`, `fail-once`, `no-verdict` or `infra`; anything else passes. |
| dwarf launcher (`sim-call`) | Ranks the rune's claimable beads with `spira-claim select`, claims the first one the scenario scripts through the lifecycle's claim, gives it a worktree on `spira/<bead>`, and runs `sim-agent` there. With `real_dwarf`, runs the `dwarf` the argv names with the stub agent as its agent. |
| unit launcher (`sim-launch`) | Records a unit as active under `run/sim-units/`, runs its command inline, then records it inactive with its exit; `is-active` answers from the record (exit 3 when not active). |
| hosted runner (`sim ci run`) | Runs a workflow job's script steps in a clean environment with `gh`, `unzip` and `cargo` shims; an expression it does not know is refused. |

### Loop worlds

`loopworld::run` builds no world directory of programs. It opens the runtime `Engine` over an in-memory journal
with every registration of the service, boots each task as the service does, and runs a `VirtualDriver` until
`until`. Every effect is answered by a double: the base is `sim::doubles::service()`, the unit effects go to a
`ScriptedUnits` manager whose unit ends return through the service's own `unit.ran` source, and the doubles for
the call, screening, batching and publishing tasks answer from one in-memory lifecycle store.

That store's rows move only through `lifecycle::bead::apply`, so a move the real store would refuse is refused
here and recorded. Dwarf sessions, the round's corpus pass and its certify leg are scripted units with fixed
virtual durations. The test registry is the real registry file and verbs under a directory of the run's own.
A `CountingProc` that refuses every spawn is planted behind an effect so the run can prove no process started.

The run fails if any process was spawned, any effect had no double, the goal row is not in its state, a
scripted flip, lift or look was not seen, or `publish` is set and no pull request was opened at the last
landing's head. `sim run` writes one `exec.log` line per effect into `$TMPDIR/sim-run-<pid>-<seed>`.

### Call worlds

`callworld::run` plays the call decision over the rune files of the harness home. Each pass states which
sessions started and exited and what is ready, and the run compares the runes actually called and the bound
resource line with `expect_calls` and `expect_bound`.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| a production locator is set (`SPIRA_LC_PASSWORD_FILE`, `SPIRA_LC_SOCKET`, `SPIRA_RUN`, `SPIRA_DB`, `SPIRA_TOML`) | `refusing to build a world while a production locator is set: ...` with the `env -u` words | unset them, or use `--pilgrim`, which sets them aside itself |
| inside the test environment with no `SPIRA_SIM_RELEASE` | `SPIRA_SIM_RELEASE is not set: inside testenv ... never builds one` | name a prebuilt release |
| `SPIRA_SIM_RELEASE` lacks `bin/`, `spira/`, `bin/spira-config` or `bin/spira-lc` | `... is not a release: it has no <part>` | point at a complete release |
| the world directory is not empty | `<dir> is not empty` | use a new directory |
| a socket path would exceed 107 bytes | `the world's <which> socket ... use a shorter world dir` | shorten the path |
| `dolt` not on `PATH` | `dolt is not on PATH: a world's store is built on it` | install it |
| the pinned `mosquitto` is missing | `the world's broker needs <path>, which is not there` | provision the pinned environment |
| a world process exits or stays silent before ready | the tail of its log, after `exited before it answered` or `did not answer within 30s` | read the log named |
| `--tree` with `--pilgrim` | usage error, exit 2 | drop `--tree` |
| a scenario that fails to parse | `scenario: ...` naming the key or step | fix the file |
| a seed's filing command exits non-zero | `seed <seed> seq <n>: seed<k> failed (exit <c>): ...` | fix the seed; the run means nothing without it |
| a goal with no probe configured | `the world configures no SIM_PROBE, so goal ... cannot be observed` | build the world with `sim world up` |
| an invariant row | `invariant <view> violated: seed <seed> seq <seq> row <json>` | see below |
| goal not reached | `goal <bead>:<STATE> unreached: seed <seed>` | see below |
| an expectation with no row | `expectation <name> unmet: seed <seed>` | see below |
| a resumed run does not match its trace | `seed <seed>: the recorded trace diverges at seq <n>` | the scenario or binary changed since the trace was recorded |
| a loop scenario with `--world` or `--repo` | `a loop scenario runs in-process: --world and --repo do not apply` | drop the flags |
| a stand-in invoked outside a world | `<VAR> is not set: sim <verb> answers only inside a world` | run it through `sim world exec` |
| `sim world down` or `sim round-vm` on a directory without the marker | `<dir> is not a sim world` | name a world |
| no `duckdb` binary | the query step fails; the tests that need it print `SKIPPED: no duckdb binary` | install it or set `SPIRA_SIM_DUCKDB` |

When a run fails, or `--keep` is given, the world is kept and its path is printed as `sim: world kept at <dir>`.
The failure line carries the seed and, for an invariant, the sequence number of the event after which the row
appeared. `sim run <scenario> --seed <seed>` repeats the run; `sim step` walks the kept world;
`exec.log` holds what each command printed; `trace.duckdb` can be queried for the state at any sequence number.
A seed not given on the command line is taken from the clock and printed.

## How it is tested

Unit tests in `src/` cover the pure parts: configuration settings, command-line recognition of a world's own
processes, seed cache refusal, the release repository copy, and the profile line.

`tests/it/` is one test binary behind the `integration` feature.

| Modules | Tier | Fakes |
|---|---|---|
| `scenario`, `scenarios_load` | Parse every shipped scenario and the shell each step becomes; refuse a scenario that names an actor the tree does not declare. | none |
| `loop_ports`, `loop_rounds`, `loop_gate`, `loop_registry`, `loop_supersede` | Loop worlds: properties of the service's tasks under virtual time. | doubles over an in-memory lifecycle store; scripted units; the real test registry on a scratch file |
| `callworld` | The call decision over the checkout's runes. | none |
| `world` | Building and tearing down a world. | a fake `Steps` in place of the release build, database, broker and lifecycle service |
| `probe`, `runstate`, `roundvm`, `ci`, `jq`, `agent`, `proctrace` | Each module's parsing and row shapes. | temp directories |
| `pilgrim` | A pilgrim world walked end to end. | none: ignored unless a prebuilt release and Dolt are present |

Not covered by an automated tier: world scenarios run end to end through `sim run` with real release programs
(no test or gate step runs one; the pilgrim walk is the only test that builds a real world, and it is ignored by
default). No test calls `drive::drive`, `verbs::run_scenario`, `verbs::step_world` or `verbs::replay_world`, so
the trace, the invariant queries, `sim step` and `sim replay` are exercised only by hand. `sim ci run` as a whole
command and the Grafana sign-in against a real server are likewise untested.
