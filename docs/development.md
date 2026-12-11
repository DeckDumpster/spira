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
| Gates and tests | `gate`, `testenv`, `test-registry`, `test-plan`, `spira-lint`. | [gates-and-tests](components/gates-and-tests.md) |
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

## What this repository owns

The boundary between this repository and everything outside it is generated from `spira/boundary`
and kept in the region below. Amend that file and run `bash spira/boundary.sh write`; never edit the
region. The gate runs `boundary.sh check` and fails when the region is stale.

<!-- BOUNDARY:BEGIN -->

### Ships in `spira` — the harness

Generic mechanism. A colleague clones this and it carries none of the operator's data.

| path | what it is |
|---|---|
| `spira/` | the harness proper — dwarf runner, sentinel and its checks, gate, hel, strand, the runes and its rune format, and lib.sh |
| `spira/boundary` | this manifest — it describes the harness, so it travels with it |
| `spira/boundary.sh` | renders this manifest into every document that publishes it; the wiki-side target is configured and skipped when unset, per rule 2 |
| `spira/conf.sh` | the one configuration surface: the loader, the key allowlist, the derived defaults, and `spira_require`, which names a missing program instead of dying as a shell error |
| `spira/exclude.sh` | keeps the beads database and its exports out of this repository — the check the gate runs, the pre-commit hook, and the installer that arms both. A beads database is never public |
| `spira/hooks/` | the pre-commit hook itself, TRACKED and armed by core.hooksPath. .git/hooks is not cloned, so a hook that lived there would reach a colleague missing and unannounced |
| `spira/hooks/commit-msg` | refuses a commit message citing a bead id the store does not hold, by the same rule `work submit` and the gate apply; TRACKED beside pre-commit |
| `spira-lint/src/rules/inventory.rs` | the fence that keeps one operator's infrastructure out of a repository meant to be cloned — repository names, hosts, paths, people, dates. It scans comments, which is where all of it was. |
| `spira/inventory-deny` | the tokens that fence refuses beyond the structural ones. Ships EMPTY: a list of somebody else's names is itself the inventory |
| `heimdall/` | the watchdog over the loop (Rust) — reads timestamps and counters, raises or clears an alert bead. Its only power is speech: it repairs nothing, restarts nothing and calls nothing |
| `repo-contract/` | what a repository declares about the environment its check rows run in (Rust library and the `repo-contract check` binary) — the flake dev shell `work checks` enters, read by `nix print-dev-env` and cached by the flake's content |
| `skew/` | is the activated release the latest published (Rust) — the hourly check that the installed release matches the most recent release tag; also the landing gate's fence against work landing in a copy nothing executes |
| `doctor/` | preflight (Rust), read-only except one reserved probe event — every missing program, unreadable database, unmapped repository and unbuilt program, named in one pass |
| `census/` | the Mimir census (Rust) — failure classes ranked by frequency from the events table, with open-remedy suppression |
| `spira/incident.sh` | turns a production event into a bead Ops can claim — systemd OnFailure or an arbitrary payload, through one control-store row per unfiled reference; deduplicates by external_ref |
| `spira/statutes/` | the SEED statute book, one file per statute. Statutes live in the beads KV store, which is per-installation, so a clone gets the mechanism and none of the law unless it ships as text |
| `spira/seed.sh` | writes those statutes into a fresh database, and never over one already in force |
| `cockpit/` | the ops pane (Rust) — how a human sees what the harness is doing and answers what it asks. Generic; it reads whatever database it is pointed at |
| `loom/` | Loom — a Rust read endpoint over the live beads graph with a per-request budget; refuses to start without a database so it cannot silently serve another harness's graph |
| `systemd/` | unit TEMPLATES. The units in force on a machine are generated from these, never edited in place |
| `install/` | the installer crate (spira-install, units-install, unit-ensure): nine sequential phases — preflight, conflict checks, config, build, database, units, hooks, cockpit, verify — ending with ready.sh; docs/install.md is the first-install route |
| `spira/uninstall.sh` | inverse of install.sh; walks owned.sh so the two cannot drift; instance-aware and refuses to guess when multiple instances are installed |
| `spira/owned.sh` | single declaration of what one installation owns outside the checkout — the load-bearing contract walked by both installer and uninstaller |
| `spira/ready.sh` | postflight: seven readiness checks after install; exit 3 when installed-but-not-ready |
| `spira/build.sh` | builds Loom and the cockpit programs; a clone that skips this gets a service that exits 2 and an empty pane |
| `testenv/src/container.rs` | rootless podman container with user systemd for the install-rehearsal suite tier |
| `docs/` | spike investigations and evidence files from the harness's own development |
| `concierge.sh` | one named Remote Control session, so a phone can reach the harness |
| `rule.sh` | enacting a statute writes the beads KV store, which is the harness's substrate |
| `spira/archive.sh` | keeps every session transcript and indexes it by time range and by the lineage id that survives a clear. The mechanism ships; the transcripts and the store they land in are the operator's own and stay out of every repository |
| `spira.toml.example` | the annotated template an operator copies to spira.toml, the one configuration source ($SPIRA_TOML) |
| `README.md` | the harness's own entry point, carrying this table |
| `AGENTS.md`, `CLAUDE.md` | how an agent works ON the harness. Distinct from the wiki repository's own agent instructions, which are how an overseer works WITH it |

### Stays in `brain` — the wiki

Everything whose write target is a page. It may read the harness freely; the harness may not require it.

| path | what it is |
|---|---|
| `wiki/` | the operator's knowledge base: pages, journal, projects, notes |
| `raw/` | source documents |
| the wiki's own agent instructions | its catalog, its chronological log, and how an overseer works with the harness |
| a tasks generator | regenerates a page listing the beads that need the operator |
| a statute-book generator | regenerates the readable copy of the statutes in force |
| its cron wrapper | runs that generator on a timer and commits only on substantive change |
| a bead-table generator | regenerates a plan table on a wiki page from the bead graph |
| that repository's own gate | one repository's landing gate, named by its row in repo-map. Every repository declares its own |
| a checkbox ticker | ticks a checkbox on the wiki page that holds it — the one cockpit tool that writes a page |
| its session guards | PreToolUse fences for the overseer's own session. A guard binds the actor who broke the rule, so they live with that actor |
| its session settings | that session's own hooks and environment |
| its skills | whatever lands its output in the wiki |

### In neither repository — data

It belongs to whoever runs the harness. No shared repository holds it, and no beads database is ever public.

| path | what it is |
|---|---|
| the beads database | served by Dolt, addressed as a path. It accumulates internal working notes and agent memories, so it is never public and never in a shared repo |
| the statutes in force | rows in that database's KV store, per-installation. A wiki may render a read-only copy; the harness ships SEED statute text an installer writes into a fresh database |
| `spira.conf`, `repo-map` | the operator's real paths, repositories and personas. The examples ship; these do not. Both are gitignored, and spira.conf is looked for outside the checkout first for that reason |
| the systemd units in force | rendered from systemd/ templates by install.sh, filled from spira.conf. Never edited in place — `systemd/install.sh --diff` is how you find out somebody did |
| the transcript archive | compressed session logs plus their index, written by archive.sh. They carry paths, credentials read aloud and everything anyone ever said, so they live outside every checkout and no shared repository holds them. Nothing deletes them: retention is the operator's decision |
| `.runtime/` | logs, worktrees, leases, cockpit state. Regenerated, machine-local, gitignored |

<!-- BOUNDARY:END -->

## Building

`make build` runs `cargo build --release --workspace`; `spira/build-tarball.sh build --workspace .` then packages a release tarball. The workspace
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

Integration tests are opt-in at the manifest. A package with a `tests/` directory sets `autotests = false`
and declares each target as `[[test]]` with `required-features = ["integration"]`, so a plain `cargo test
-p <crate>` runs unit tests only and the same command with `--features integration` runs both. The
`integration-opt-in` lint rule refuses a `tests/` file with no `[[test]]`, a target declared without the
feature, and a declared path that is not on disk.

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
| List the `-p <crate>` words for your diff | `work crates [<base>]` |
| Run the pre-submit checks | `work checks` (`work checks --list` prints them) |

`testenv` merges the branch onto its landing ref before testing, unless `--bare-tip` is given. Its last
line is the verdict: `VERDICT GREEN` (exit 0), `VERDICT RED` (1), `VERDICT FAULT` (2 or 3: the runner
failed and nothing is known about the tree) or `VERDICT EMPTY` (5: nothing was selected). Exit 66 means the
container image for the tree has not been built; `testenv container image` manages it. `testenv --profile
<p>` chooses the cargo profile, and `testenv status [--json]
<results-dir>` is the one reader of a finished run's results.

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
docs/test-plan` checks the files, and the `plan-matrix` lint rule refuses a Rust `// covers:` line naming an
undeclared use case.

## Static fences

A fence is a check of the tree that runs no tests. Each must print how much it checked, so a fence that
examined nothing fails instead of passing.

| Fence | What it refuses | Run it with |
|---|---|---|
| `spira-lint` | 76 rules over one walk of the tree; the conventions section below lists the important ones. | `gate lint-run --tree . --base <rev>` runs the `gate.steps` lint step as the gate does, or `work checks`. For one rule, `spira-lint --only <rule>`. |
| `lifecycle-guard` | Code that reads or writes lifecycle state by any path other than `spira-lc`. | `lifecycle-guard --gate .` |
| `spira/build-fence.sh` | A change to a manifest or crate source that does not compile. | Run by the gate and by `work checks`; `make build` is the same compile. |
| `gate fixture-config` | A fixture config that does not resolve against the tree's registry. | `gate fixture-config --tree . --base <rev>` |
| `gate spawn-tally` | A program start in a library `spira-runtime` links that goes past the starts tally: not through `ports::Counted`, `ports::SysProc` or `spira_config::bounded`, and not allowed with a reason. | `gate spawn-tally --tree . --base <rev>` (judged by the gate and the round, not by `work checks`) |
| `spira/boundary.sh check` | A path that `spira/boundary` lists as shipped and the tree lacks, and a stale rendered copy of that ownership table. The table is rendered by `bash spira/boundary.sh write` into the region between the `BOUNDARY:BEGIN` and `BOUNDARY:END` markers of `docs/development.md`; amend `spira/boundary`, never the region. | `bash spira/boundary.sh check` |

`gate.steps` is the definition of the gate, read from the tree under judgement. It has three directives:
`step <command>` is one element of an `&&` chain; `bin <VAR> <package>` builds a package from the tree and
passes its path as `$VAR`, so a branch that changes a tool is judged by its own build; `own <path>` marks a
path whose change must be certified by its own gate before a round takes it. `gate fences --tree .` prints
each fence step as `name<TAB>command`, and `gate --definition` prints the whole command the landing ref
defines (`--json` adds the land mode, the source and whether a testenv gate has a build tier). A step that meets a tool failure must exit 75, not 1, so the gate does not blame the branch. Every
fence prints a line `fence: <name> checked <n> <unit>` on success. A trial that exits 0 while a fence it ran
is missing its line, or reports `checked 0`, is `NO_VERDICT` with `reason=fence-silent`, never a pass.

`lifecycle-guard [--gate] <path>...` has no allow list: a finding is cleared by
moving the access behind `spira-lc` or deleting it.

`spira-lint` exits 0 clean, 1 on a finding, 2 on a usage error, 3 when a rule refused to report clean (it
had nothing in scope or lacked an input) and 4 when the tree could not be walked. Where violations predate a rule they sit in an
allow list under `spira-lint/`; the lists only shrink, and a file with fewer violations than its recorded
count fails until the count is lowered.

## How a change travels

1. **A bead is claimed.** A dwarf (or you, under a manual hold) works in the worktree
   `<run>/worktree/<bead>` on branch `spira/<bead>`. A manual hold holds the bead; it does not mark the
   worktree as occupied. The worktree's git hooks apply the cheap lint rules
   and refuse a commit message citing a bead the store does not hold.
2. **Submit.** `work submit` runs the rows of `.spira/checks.toml` (`clippy --fix` over the affected crates,
   whose fixes `work` commits to the branch; `plain-build`, which checks the changed crates and their dependents
   with default features and no test targets, and is left to the round if cut at its budget; and `spira-lint`
   on the diff) plus one row per fence in `gate.steps`, then moves the bead to `SUBMITTED`.
3. **Gate.** `gate <branch>` merges the branch onto its landing ref, runs the fences, selects and runs the
   tests, and prints `PASS`, `FAIL`, `NO_VERDICT` (exit 75) or `BASE_FAIL` (exit 76). A pass records the
   tip as certified.
4. **Round.** The certified tip is screened, batched with others, and the merged tree is built and tested
   whole. A red is attributed to its owner, which is ejected; the survivors are judged again.
5. **Landing.** A green round fast-forwards the landing ref.
6. **Release.** For the harness's own repository the landing builds a release from the round's binaries and
   activates it. The published path then cuts a tag, runs acceptance on a clean machine and publishes.

See [rounds and landing](components/rounds-and-landing.md) and [install](install.md) for the last three.

### Working by hand

Arm the tracked git hooks once per checkout with `bash spira/exclude.sh install [<root>]`. It writes the
`.gitignore` stanza that keeps bead data out of the repository and points `core.hooksPath` at
`spira/hooks`, a tracked directory, because `.git/hooks` is not cloned.

| Hook | Refuses |
|---|---|
| `pre-commit` | Bead data among the staged files (`exclude.sh staged`), a finding of the cheap lint rules on the tree being committed, and a commit under a dwarf's identity on the base branch (`branch-guard.sh staged`). |
| `commit-msg` | A message citing a bead id the store does not hold. |
| `reference-transaction` | Deleting a bead branch by any path other than `hel`. |

A build run by hand (a hotfix, a merge, a `testenv` run of your own) sets `CARGO_TARGET_DIR` to
`<root>/<purpose>/target`, where `<root>` is one of the directories in `spira.hand_target_roots`
(`<run>/hand-build` unless set otherwise; list one per disk you build on). The scheduler task `sweep.target`
removes such a `target`, and only that, once nothing under it has been written for
`spira.hand_target_idle_secs` and no process holds it, and the host sweep watches each root's filesystem for
free space. A target directory anywhere else is nobody's to reap.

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

### Adding a decider

A decider is a task whose decision does no input or output: it is called with the event, the time, the
facts it declared and the values of its declared config keys, and answers with effects, the state to carry
and when to wake next (`decider`). Adding one edits nothing outside its own directory:

1. Create `deciders/<name>/`.
2. In it write `task.toml`, which names no `group`: `name`, `mode`, and what the row carries, which is
   `wakes` (store prefixes), `reads` (store lookups that wake nothing), `effects`, `keys` (the config keys
   whose values reach the decider).
3. In `src/lib.rs` export `Decide`, which implements `decider::Decider`: `configure` reads the values of
   the declared keys once at start, and a value it refuses stops the start, naming the task. `ROWS` names the
   facts it reads, `WATCHES` what in the wiki, run or queue wakes it, and `min_gap_ms` the shortest time
   between two turns. Add `README.md`
   saying what it decides, and unit tests beside the code.
4. For a test through the scheduler's own call path write `tests/it.rs`: it is a module of the `deciders`
   crate's `it` test, and builds its row from its `task.toml` (see `deciders/claim-count/tests/it.rs`).

The `deciders` crate's build finds each directory, and `spira-runtime`'s build composes each row from the
declaration; no manifest, table, host method or settings field names the decider. The crate is
`decider-crate`, so `spira-lint`'s `decider-pure` rule holds every file under `deciders/`.

### Adding a scheduler task

A task that is not a decider is one row of type `task_kernel::Task`, declared in the `TASKS` list of the group crate that owns its
logic (`tasks-<group>/src/lib.rs`), and declared by a `task.toml`. Nothing
central lists every task: `spira-runtime`'s build reads the `task.toml` files under the workspace and
generates the table the scheduler iterates.

1. Write the handler as a pure function from an event and the task's own history to commands. It does no
   input or output; anything outside the process is an effect with a runner.
2. Add the row: `name`, `reads` (the store prefixes that should wake it), `plane` and `signal` (which
   effects run through a halt), `boot`, `cadence_ms`, `effects` and `runners`, `keys`, and `build`. What the row asks of the service's effects or
   settings is a method of the group's `Host` (or `Config`) trait, implemented in `spira-runtime/src/hosts/`.
   A decider is a directory, `deciders/<name>/`, that the build turns into a row; `runtime-watchers` holds no
   task, only the engine's own checks.
3. Beside the task's code add a `task.toml` giving its `name`, its default `mode` (`observe` or `act`) and the
   `group` type that holds its row (`crate_name::Type`). The scheduler refuses to start with a row no
   `task.toml` declares, or a declaration no group has a row for.
4. Declare the effects on the row. The simulator's quiet world answers every effect the composed rows declare, so
   nothing under `sim/` changes.
5. Test the handler with `TaskRig`, under virtual time and with no process.

`spira-runtime check-config` proves every key the task table reads resolves. To remove a task, delete its `task.toml` and its row
(for a decider, its directory); activation drops
an operator override naming it. The handler shapes and triggers are described in
[runtime tasks](components/runtime-tasks.md).

### Adding a topic

Topics are not declared in a registry; a topic's family is its shape with the variable levels written `+`,
computed by `spira_pub::topics::family`. To add one:

1. Publish through `spira_pub::Publisher::publish(class, topic, &value)`, or `Reporter` for a one-shot
   condition. Choose the class: `state` is retained and must be cleared with `Publisher::clear` when the
   thing it describes ends; `chatter` is an event and is forgotten.
2. Make the payload one JSON object, and pass variable levels through `topics::segment`.
3. A long-lived publisher calls `resident()` and re-sends its retained values from an `on_connect` hook, so
   subscribers are told when it goes and state survives a broker restart. A topic a task publishes from a
   turn is published by the scheduler's resident source (`spira-runtime`, `pr_topics::source_publisher`),
   never by the program that runs the turn: that program ends with the turn, and its going would be
   announced as the topic's source gone.
4. Add the family to the table in [messaging and law](components/messaging-and-law.md).

From a script, `spira-pub --as <name> --topic <topic> --class <state|chatter> < payload.json` does the
same; exit 2 is a refusal that a retry cannot fix.

### Adding a unit template

1. Add the template to `systemd/`. Set `PATH` outright to the launcher path, name programs as
   `@SPIRA_PROD_ROOT@/bin/<name>`, and use only `@KEY@` placeholders the renderer fills; an unfilled one is
   refused. Give a long-running service start limits.
2. Add it to the manifest in `install/src/manifest.rs`, saying when an instance gets it and whether it is
   enabled at install.
3. Where the default is wrong, say so: `X-Spira-StartWhenChanged=<paths>` starts a oneshot when its paths
   change, and `# first-run: skip <reason>` keeps a oneshot from running after each activation. Every
   activation restarts every running long-lived service; there is no opt-out.
4. Prefer a scheduler task to a timer. Only the backup pair and the watchdog are timers.

`units-install --render` prints
what a template renders to, and `units-install --list-manifest` what the manifest holds. Code refers to an
installed unit through `spira_config::unit::unit_name`, never as a bare `spira-<name>.service` literal.

## The simulator

The simulator runs the loop under virtual time with every choice drawn from one seed, so a run can be
repeated exactly. Use it when the behaviour under test is an interaction over time: a task's timers, two
tasks racing, a scheduler crash between two store writes, a round that goes red and recovers.

| Write | When | Where |
|---|---|---|
| A `TaskRig` test | One handler's decisions. | Beside the task in `spira-runtime`. |
| A loop-world test | Several tasks through the real engine, with every effect a double and no process started. | a `loop` scenario in `spira/sim/scenarios/`, played by `spira/sim/tests/scenarios.rs`. |
| A scenario file | A named situation worth keeping. | `spira/sim/scenarios/<name>.toml`; `sim run <name> [--seed N]` runs it. |

A failing run prints `seed <N>: <why>`; `sim run <scenario> --seed <N>` repeats it. See [simulator](components/simulator.md).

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
| No new shell | New fences are lint rules and new tests are Rust tests. | `fence-scripts`, `lib-sh-shims` |
| Every program reports | A crate that builds a binary depends on `spira-otel` and reports its run. | `otel-binaries` |
| External programs are declared | Anything the harness invokes is listed in `spira/deps.toml`. Nothing is installed by downloading and running a script. | `deps-lint`, `no-download-install` |
| Mechanism, not inventory | The repository is cloned by people whose machines are not the author's, so tracked files, comments included, name no repository, host, person, account or date of one installation. `spira/inventory-deny` adds tokens to refuse and ships empty. | `inventory` |
| One language runtime | A repository that declares `runtime` in `.spira/testenv.toml` holds source and test files for that runtime only. | `one-runtime` |
| No scratch files | Notes and scratch files do not sit at the repository root. | `scratch-fence` |
| The Concierge is not typed at | The Concierge's session is told things by topics and mail, never by keystrokes sent to its pane. | `concierge-send-keys-fence` |
| Nothing reads the system journal | No shipped code reads journald; a program's state comes from its owning command. | `journal-reads` |
| Tests leave nothing behind | A test does not leak temporary files, environment edits or executable bits, and never asserts a measured duration against a constant. | `tmp-leak`, `env-set-var-leak`, `chmod-exec-leak`, `wall-clock-budget` |
| A check proves it can fail | A check that finds nothing must first be shown to find a planted offender; a fixture pins a configured value to something other than its default, so a literal in the code cannot pass. | Review; each rule's own tests |

A considered exception is marked on the line with the rule's marker and a reason (`batch-job: <why>`,
`loop-safe: <why>`, `clock-safe: <why>`); the full list of rules, allow lists and markers is in the
[spira-lint document](../spira-lint/README.md).
