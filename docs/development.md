# Development

This guide is for changing the harness itself. It covers how the source is laid out, how it is built and
tested, the static checks a change must pass, the path a change takes to a running release, and the
recipes for the additions made most often. [Architecture](architecture.md) explains how the parts fit;
this document explains how to work on them.

## Workspace layout

The repository is one cargo workspace. Each crate has a `README.md` in its own directory, and the crates
are documented in groups under `docs/components/`.

| Group | What its crates do | Document |
|---|---|---|
| Foundations | Ports onto the operating system, path constants, test scaffolding, telemetry. | [foundations](components/foundations.md) |
| Configuration and releases | `spira-config`, `release`, `install`, `doctor`, `skew`, `repo-contract`. | [configuration-and-releases](components/configuration-and-releases.md) |
| Stores | The control store's contract, engine, client and projection; planning-store durability; `loom`. | [stores](components/stores.md) |
| Lifecycle | The state machines, the one program that applies them, and the guard against other paths. | [lifecycle](components/lifecycle.md) |
| Runtime | The scheduler's contract and host, the watchdog, `world`, `dwarves`, `slay`, `ctrl`. | [runtime](components/runtime.md) |
| Runtime tasks | The catalogue of jobs the scheduler hosts. | [runtime-tasks](components/runtime-tasks.md) |
| Dwarves and work | `dwarf`, `work`, `bead`, claim order, the planner, the tending personas. | [dwarves-and-work](components/dwarves-and-work.md) |
| Gates and tests | `gate`, `testenv`, `suite-select`, `test-registry`, `test-plan`, `spira-lint`. | [gates-and-tests](components/gates-and-tests.md) |
| Rounds and landing | `queue`, `batcher`, `landing-pass`, `sift`, `round-vm`, `hel`, `forge`. | [rounds-and-landing](components/rounds-and-landing.md) |
| Detection and repair | Reconcilers, `heimdall`, `strand`, `watchtower`, `incident` and the other detectors. | [detection-and-repair](components/detection-and-repair.md) |
| Messaging and law | The bus, mail, statutes, runbooks. | [messaging-and-law](components/messaging-and-law.md) |
| Cockpit | The terminal layout, the ops pane, the collector, review flows. | [cockpit](components/cockpit.md) |
| Intake | Sources that file work without the operator. | [intake](components/intake.md) |
| Simulator | The loop under virtual time. | [simulator](components/simulator.md) |

Three directories are not Rust. `spira/` holds the shell scripts, hooks, the configuration registry and
run-time data files; `systemd/` holds the unit templates; `.github/workflows/` holds CI. They are described
in [scripts, units and workflows](components/scripts-units-and-workflows.md). At the root, `gate.steps`
defines the gate, `flake.nix` pins the external tools, `rust-toolchain.toml` pins the compiler, and
`.spira/checks.toml` lists the checks run before a branch is submitted.

## Building

`make build` runs `cargo build --release --workspace`. `make dist` adds a release tarball. The workspace
manifest defines three profiles that matter:

| Profile | Used for | Settings |
|---|---|---|
| `release` | Programs that ship in a release. | Optimisation level 2, no link-time optimisation, 16 codegen units, so the link is a plain linker pass over cached objects. |
| `unittest` | Test builds in a gate or round. | Inherits `release`; the workspace's own crates are unoptimised, dependencies stay at level 2 so their objects are shared with the release build. |
| `dev` | A developer's own builds and the gate's tools. | Line-table debug info only; `spira-lint`, `lifecycle-guard` and their parsers are optimised because every gate runs them over the whole tree. |

**The leased build directory.** Builds do not share one `target/`. A dwarf session, a gate and a round each
lease an owned directory and use it as `CARGO_TARGET_DIR`:

```
spira-build-dir lease --who <label> --pid <pid> --repo <name> [--root <tree>]
```

It prints the directory. The lease is tied to the process id, so a directory whose holder has died can be
reused, and `spira/target-clean.sh` makes a reused directory safe for a different tree by cleaning the
workspace crates whose bytes differ. The bases come from `spira.dwarf_build_base`, which `doctor` requires
and warns about when it is on a memory filesystem.

**The compilation cache.** Every cargo call the harness makes goes through `sccache`. `spira-config`'s
`build` module is the one place that decides the wrapper, the cargo home and whether cargo's incremental
cache is used (a one-shot build turns it off); no other tool spells those out. When
`spira.sccache_dav_addr` is set, the cache is the shared WebDAV store that `sccache-dav` serves, so a
round, a gate and a dwarf reuse each other's objects. `doctor` fails when `sccache` is absent or built
without that backend.

## Tests

Tests are Rust tests in two tiers, and both are defined once, in `spira-config`'s `unit_tier` module, so
the gate and the round issue the same cargo invocation.

| Tier | What it is | Invocation |
|---|---|---|
| Unit | Tests in a crate's library and binary targets. | `cargo nextest run ... --features integration <selection> --lib --bins` |
| Integration | A crate's `tests/` targets, including the simulator's scenarios. Every such target is gated behind the `integration` feature. | `cargo nextest run ... --features integration <selection> --test '*'` |

`nextest` runs one process per test under a deadline; `.config/nextest.toml` terminates a test after two
slow periods, with a longer period for integration tests. A gate selects the crates a change touches and
the crates that depend on them; a round runs both tiers over the whole workspace.

**The sandbox.** Test binaries never run against the caller's installation. `.cargo/config.toml` sets
`tools/test-sandbox/runner` as the runner for every test binary: it starts the binary inside `bwrap` with a
read-only root, empty home and temporary directories, a cleared environment and no network, and refuses to
run at all without `bwrap`.

**Running tests the way the gate does.**

| To | Run |
|---|---|
| Run the tests of the crates your branch affects | `testenv --suites unit-tests <branch> [<repo>]` |
| Choose where they run | add `--runner container` or `--runner sandbox` |
| Narrow to crates or tests | add `--crates ...` or `--tests ...` |
| Run everything | `make test` (`tools/test-sandbox/runner --around cargo test --workspace --features integration`) |
| List the `-p <crate>` words for your diff | `work crates [<base>]` |
| Run the pre-submit checks | `work checks` (`work checks --list` prints them) |

`testenv` merges the branch onto its landing ref before testing, unless `--bare-tip` is given. Its last
line is the verdict: `VERDICT GREEN` (exit 0), `VERDICT RED` (1), `VERDICT FAULT` (2 or 3: the runner
failed and nothing is known about the tree) or `VERDICT EMPTY` (5: nothing was selected). Exit 66 means the
container image for the tree has not been built; `testenv container image` manages it.

**Test scaffolding.** Use `testkit::TempDir` for scratch space, `ChildGuard` for any process a test starts,
`testkit::env` for environment edits, `write_exe` for executable fixtures and `bin_exe("name")` for a built
program (it refuses a binary older than its sources). Tests do not sleep and do not assert on the real
clock; they take a `VirtualClock` from `ports`. Each of these is enforced by a lint rule.

**Test ids.** Every Rust test carries `#[test_id(t......)]` above `#[test]`, an id that survives renames.
Ids are minted, never typed: `test-registry mint` prints one and `test-registry stamp --path <file>` writes
one above each unstamped test in a file. Lint refuses an unstamped test, a duplicated id, and a branch that
removes the last test an active registry row names.

**The test registry.** The registry records tests that are switched off. `test-registry disable --test
test:<id> --bead <id> --reason <text> --actor <who> [--until <time>]` stops a test running;
`quarantine` keeps it running and ignores its result; `activate` removes the row. `test-registry deny-list
--at <time>` prints the rows in force, which is what a gate fixes at its start. A test that fails and then
passes on the same tree is disabled by the gate itself, with a bead filed to fix it. `test-registry flips`
and `rates` list the unstable tests.

**The use-case catalogue.** The behaviours tests are meant to protect are declared as use cases in TOML
files under `docs/test-plan/`, one file per area. A use case has an `id` (`UC-<area>-NN`), a `tier` from
`T0` to `T4` (the cheapest kind of test that would catch a regression), a `statement`, and optionally an
`uncovered` table that must give a reason, a date and a bead. `test-plan validate --catalogue-dir
docs/test-plan` checks the files, and the `plan-matrix` lint rule refuses a change that removes a use
case's last cover.

## Static fences

A fence is a check of the tree that runs no tests. Each must print how much it checked, so a fence that
examined nothing fails instead of passing.

| Fence | What it refuses | Run it with |
|---|---|---|
| `spira-lint` | 76 rules over one walk of the tree; the conventions section below lists the important ones. | `bash spira/lint-staged.sh --tree` builds this tree's `spira-lint` and runs it under the fixture config. Add `--only <rule>` for one rule, `--diff <rev>` for findings on changed lines only. |
| `lifecycle-guard` | Code that reads or writes lifecycle state by any path other than `spira-lc`. | `lifecycle-guard --gate .` |
| `spira/build-fence.sh` | A change to a manifest or crate source that does not compile. | Run by the gate; `make build` is the same compile. |
| `gate fixture-config` | A fixture config that does not resolve against the tree's registry. | `gate fixture-config --tree . --base <rev>` |
| `spira/boundary.sh check` | A stale ownership table in the repository README. | `bash spira/boundary.sh check` |

`gate.steps` is the definition of the gate, read from the tree under judgement. It has three directives:
`step <command>` is one element of an `&&` chain; `bin <VAR> <package>` builds a package from the tree and
passes its path as `$VAR`, so a branch that changes a tool is judged by its own build; `own <path>` marks a
path whose change must be certified by its own gate before a round takes it. `gate fences --tree .` prints
each fence step as `name<TAB>command`, and `gate --definition` prints the whole command the landing ref
defines. A step that meets a tool failure must exit 75, not 1, so the gate does not blame the branch.

`spira-lint` exits 0 clean, 1 on a finding, 3 when a rule refused to report clean (it had nothing in scope
or lacked an input) and 4 when the tree could not be walked. Where violations predate a rule they sit in an
allow list under `spira-lint/`; the lists only shrink, and a file with fewer violations than its recorded
count fails until the count is lowered.

## How a change travels

1. **A bead is claimed.** A dwarf (or you, under `hold.sh <bead>`) works in the worktree
   `<run>/worktree/<bead>` on branch `spira/<bead>`. The worktree's git hooks apply the cheap lint rules
   and refuse a commit message citing a bead the store does not hold.
2. **Submit.** `work submit` runs the rows of `.spira/checks.toml` (`clippy` over the affected crates and
   `spira-lint` on the diff) plus one row per fence in `gate.steps`, then moves the bead to `SUBMITTED`.
3. **Gate.** `gate <branch>` merges the branch onto its landing ref, runs the fences, selects and runs the
   tests, and prints `PASS`, `FAIL`, `NO_VERDICT` (exit 75) or `BASE_FAIL` (exit 76). A pass records the
   tip as certified.
4. **Round.** The certified tip is screened, batched with others, and the merged tree is built and tested
   whole. A red is attributed to its owner, which is ejected; the survivors are judged again.
5. **Landing.** A green round fast-forwards the landing ref.
6. **Release.** For the harness's own repository the landing builds a release from the round's binaries and
   activates it. The published path then cuts a tag, runs acceptance on a clean machine and publishes.

See [rounds and landing](components/rounds-and-landing.md) and [install](install.md) for the last three.

## Recipes

### Adding a configuration key

1. **Registry file.** Create `spira/conf.d/SPIRA_<NAME>` with `TYPE=`, `GROUP=`, `DOC=`, optionally
   `SCHEMA=` and `MAX=`, and a `DEFAULT` block holding one default statement. The field in the document is
   the name without `SPIRA_`, in lower case.
2. **Delta fragment.** Add `spira/config-delta.d/<bead>.toml` declaring the key under `[spira]` with the
   value an existing installation should receive. Activation writes it into the operator's document. Do not
   edit `spira/config-delta.toml`; only the round's fold of the fragments may change it.
3. **Fixture config.** Add the key to `spira/testlib/complete.toml`, the document lints and fences resolve
   against, and to `spira/conf.key-history`.
4. **Read it** through `spira_config::process::cfg("SPIRA_<NAME>")`, never from the environment. A
   scheduler task also lists it in its row's `keys`.

The rules `config-delta`, `config-delta-folded`, `config-fixture`, `config-key-registered` and
`config-env-read` refuse a change that skips a step. To remove a key, `spira-config retire <spira.key>
--bead <id>` makes the three source changes and prints what is left for you; `release config-stage <tree>`
prints a config spec with a tree's delta applied, for testing a tree under its own keys.

### Adding a scheduler task

A task is one row of type `tasks::Task` in a family file under `spira-runtime/src/tasks/`.

1. Write the handler as a pure function from an event and the task's own history to commands. It does no
   input or output; anything outside the process is an effect with a runner.
2. Add the row: `name`, `reads` (the store prefixes that should wake it), `plane` and `signal` (which
   effects run through a halt), `boot`, `cadence_ms`, `effects` and `runners`, `keys`, and `build`. A row in
   a family slice is a task that boots; there is no second list.
3. Name the task in the default of `SPIRA_TASK_MODES` as `observe` or `act`. The scheduler refuses to start
   with a task missing from that key.
4. Give every effect a double in `sim::doubles::TASK_EFFECTS`. A test in `spira-runtime` compares that
   table with the task table, so an effect without a double fails.
5. Test the handler with `TaskRig`, under virtual time and with no process.

`spira-runtime check-config` proves every key the task table reads resolves. To remove a task,
`spira-config retire --task <name> --bead <id>` drops it from the default modes and records it under
`removed_tasks`. The handler shapes and triggers are described in
[runtime tasks](components/runtime-tasks.md).

### Adding a topic

Topics are not declared in a registry; a topic's family is its shape with the variable levels written `+`,
computed by `spira_pub::topics::family`. To add one:

1. Publish through `spira_pub::Publisher::publish(class, topic, &value)`, or `Reporter` for a one-shot
   condition. Choose the class: `state` is retained and must be cleared with `Publisher::clear` when the
   thing it describes ends; `chatter` is an event and is forgotten.
2. Make the payload one JSON object, and pass variable levels through `topics::segment`.
3. A long-lived publisher calls `resident()` and re-sends its retained values from an `on_connect` hook, so
   subscribers are told when it goes and state survives a broker restart.
4. Add the family to the table in [messaging and law](components/messaging-and-law.md).

From a script, `spira-pub --as <name> --topic <topic> --class <state|chatter> < payload.json` does the
same; exit 2 is a refusal that a retry cannot fix.

### Adding a unit template

1. Add the template to `systemd/`. Set `PATH` outright to the launcher path, name programs as
   `@SPIRA_PROD_ROOT@/bin/<name>`, and use only `@KEY@` placeholders the renderer fills; an unfilled one is
   refused. Give a long-running service start limits.
2. Add it to the manifest in `install/src/manifest.rs`, saying when an instance gets it and whether it is
   enabled at install.
3. State how activation should treat a running instance, where the default is wrong:
   `X-Spira-NoRestart=<reason>`, `X-Spira-RestartWhenIdle=<how>`, `X-Spira-StartWhenChanged=<paths>`, or
   `# first-run: skip <reason>` for a oneshot that must not run after each activation.
4. Prefer a scheduler task to a timer. Only the backup pair and the watchdog are timers.

`install/tests/units_lint.rs` renders the real templates and checks them. `units-install --render` prints
what a template renders to, and `units-install --list-manifest` what the manifest holds. Code refers to an
installed unit through `spira_config::unit::unit_name`, never as a bare `spira-<name>.service` literal.

## The simulator

The simulator runs the loop under virtual time with every choice drawn from one seed, so a run can be
repeated exactly. Use it when the behaviour under test is an interaction over time: a task's timers, two
tasks racing, a scheduler crash between two store writes, a round that goes red and recovers.

| Write | When | Where |
|---|---|---|
| A `TaskRig` test | One handler's decisions. | Beside the task in `spira-runtime`. |
| A loop-world test | Several tasks through the real engine, with every effect a double and no process started. | `spira/sim/tests/it/loop_*.rs`, building a `loopworld::Script`. |
| A scenario file | A named situation worth keeping. | `spira/sim/scenarios/<name>.toml`; `sim run <name> [--seed N]` runs it. |

A failing run prints `seed <N>: <why>`; `sim run <scenario> --seed <N>` repeats it. World scenarios, which
run real programs from a release against a private store, are not run by the gate; run them by hand with
a prebuilt release. See [simulator](components/simulator.md).

## Conventions the code enforces

Each convention below is checked by a lint rule, a clippy setting or a test, and fails the gate.

| Convention | What it means | Enforced by |
|---|---|---|
| Ports, not system calls | Code takes its clock, randomness, child processes, files and sockets through the `ports` traits, so it runs unchanged in the simulator. Every subprocess, socket and network call has an explicit deadline. | `call-deadline`, `loop-blocking`, `test-real-clock`, `time-only-wait`; `forge::fork_scan` in tests |
| No fixed absolute paths | An operating-system path comes from a `system-paths` constant; everything else comes from configuration. Nothing names one operator's machine. | `compile-time-path`, `config-literal-fallback`, `inventory` |
| Configuration through one door | Keys are read with `process::cfg`, are registered, and are never read from the environment. | `config-door`, `config-fence`, `config-env-read`, `config-key-registered` |
| State through one door | Lifecycle state is read and written only through `spira-lc`; bead content only through the content door. No raw SQL. | `lifecycle-guard`, `store-door`, `bdq-read`, `core-full-list`, `clippy.toml` |
| State is not parsed from text | Tools ask the owning program for JSON (`gate status`, `release status --json`, `round-vm status --json`) and do not read its files or scan processes. | `state-from-text` and the `*-state-readers` rules |
| Payloads on stdin | A JSON payload or body reaches a program on standard input, not through arguments or the environment. | `payload-argv-lint`, `bd-stdin-lint` |
| Named arguments | Newer programs take `--name value` arguments and refuse bare ones (`test-registry`, `spira-pub`). | Each program's own parser |
| Release tools by release | A program finds another harness program with `release_env::tool`, and a spawned script gets its own release first on `PATH`. | `release-tool-exec`, `release-spawn-env` |
| Deterministic output | A hash map is sorted before it is printed, written or joined. | `hash-iter-output` |
| No new shell | New fences are lint rules and new tests are Rust tests. | `fence-scripts`, `no-new-shell-suite`, `lib-sh-shims` |
| Every program reports | A crate that builds a binary depends on `spira-otel` and reports its run. | `otel-binaries` |
| External programs are declared | Anything the harness invokes is listed in `spira/deps.toml`. | `deps-lint` |

A considered exception is marked on the line with the rule's marker and a reason (`batch-job: <why>`,
`loop-safe: <why>`, `clock-safe: <why>`); the full list of rules, allow lists and markers is in the
[spira-lint document](../spira-lint/README.md).
