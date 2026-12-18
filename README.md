# Spira

Spira is a harness that turns written work items into landed, released commits, using agent sessions as the
workers. It runs on one Linux machine, for one operator, against one or more registered git repositories,
and it watches and repairs its own loop: detectors apply bounded remedies, file work items for faults that
need thought, and reach a person only when nothing else is left. It is for an engineer who wants agents to
carry changes from a written request to the main line without supervising each one, and who wants every
change judged before it lands.

## What it does

The walk below follows one work item. Each term links to its entry in the [glossary](docs/glossary.md);
[concepts](docs/concepts.md) introduces the same terms in reading order.

```mermaid
%%{init: {"flowchart": {"nodeSpacing": 15, "rankSpacing": 25}}}%%
flowchart TD
  filed["Item filed"] -->|"cover sheet"| claim["Claim"]
  claim --> session["Session"]
  session --> submit["Submit"]
  submit -.->|"fast-tier red"| claim
  submit --> gate["Gate"]
  gate -.->|"gate red"| claim
  gate --> round["Round"]
  round -.->|"screen, eject"| claim
  round --> land["Landing"]
  gate -->|"no round"| land
  land --> release["Release built"]
  release --> activate["Activation"]
  activate --> force["In force"]
  activate -.->|"fails"| previous["Old release kept"]
  session -.->|"ask"| held["Held"]
  held -.-> claim
```

A dotted line leaves the forward path. The screen is the check of a certified branch, rebasing it if it must,
before a round takes it. `push` and `hold` repositories have no round, and only the harness's own repository under `queue.local`
goes on to a release; elsewhere the path ends at landing. A failed activation sends no item back: the landing
stays recorded and the previous release stays or is restored.

1. **A work item is filed.** A work item is a [bead](docs/glossary.md): a title, a body that says what to
   build and how to accept it, labels, a priority and dependencies. A person files it, or the harness does,
   from a forge issue or from one of its own detectors. Work for a builder stays as written: first Skuld, a
   persona of its own, adds a cover sheet to the same item (or asks a question, or says why not), and then
   one builder gets both. An item filed from an issue closes that issue when its work settles.
2. **A worker claims it.** A [rune](docs/glossary.md) is a persona declared in files; a
   [dwarf](docs/glossary.md) is one worker session started from a rune. The dwarf
   [claims](docs/glossary.md) the bead under a [lease](docs/glossary.md), so a session that dies cannot
   keep it.
3. **The dwarf works.** It starts an [agent](docs/glossary.md), a coding agent the rune names, as a program
   in a private git worktree on a branch of its own. Between Spira and that program is an
   [adapter](docs/glossary.md), which turns the agent's output into a [saga](docs/glossary.md): the session's
   record, which every reader of a session reads. One adapter reads Claude Code, and is what
   every session uses as shipped. A second speaks the Agent Client Protocol (ACP) to a tool the
   configuration names; none is named until the operator adds one ([dwarf](dwarf/README.md)). A rune may place its sessions on a
   registered [executor](docs/glossary.md), whose adapter program also answers the executor verbs. The agent
   runs the repository's checks and submits the branch at a named commit; the dwarf then rebases, lints and
   builds it.
4. **The branch is judged alone.** Except in `pr` mode, where the pull request's CI judges it, a
   [gate](docs/glossary.md) merges the branch onto the repository's
   [landing ref](docs/glossary.md), runs static checks, builds, runs the tests the change needs, and prints
   one verdict. A check that could not run is reported as "could not tell", never as a pass.
5. **Branches are judged together.** Where the repository's [land mode](docs/glossary.md) asks for it,
   branches that passed alone are merged into one tree and tested as a [round](docs/glossary.md). A red
   round is not sent back whole: the member that owns each failure is ejected and returned to a dwarf with
   the evidence, and the rest are judged again.
6. **The tree lands.** A round lands only with a [certificate](docs/glossary.md) for exactly the tree that is
   about to become the landing ref. Depending on the land mode the harness pushes, opens a pull request, or
   records the branch as held for a person.
7. **A release is activated.** When the repository is the harness itself and lands by `queue.local`, the
   binaries the round tested are built into a [release](docs/glossary.md), an immutable directory of one
   commit's programs, and [activation](docs/glossary.md) makes it the running one. An activation that fails
   after the switch restores the previous release.

### A session

The agent's calls pass the fences (the rune's tool list and the hooks, which refuse) and reach the stores
only through `work`. Each part says whether it is in force: whether `dwarf` does it today.

On this host (`local`, the default):

```mermaid
flowchart TD
  dwarf["dwarf: in force"] -->|"starts"| agent["agent: in force"]
  fences["fences: in force"] -.->|"refuse"| agent
  agent -->|"calls"| work["work: in force"]
  agent -->|"output"| adapter["adapter: in force"]
  adapter --> saga["saga: in force"]
```

In a container, for a tool that speaks ACP. As shipped no such tool is configured, so every session starts on
the host. The fences judge each call the tool asks permission for; reads a tool does not ask about pass no fence yet.

```mermaid
flowchart TD
  dwarf["dwarf: in force"] -->|"starts"| agent["boxed agent: with an ACP tool"]
  fences["boxed fences: calls asked about"] -.->|"refuse"| agent
  agent -->|"calls"| work["boxed work: with an ACP tool"]
  agent -->|"output"| adapter["adapter: with an ACP tool"]
  adapter --> saga["saga: with an ACP tool"]
  work -->|"submit needing checks"| checks["boxed checks: with an ACP tool"]
```

On a registered executor. In force there: the tool list and the mail and amendment hooks. The other hooks are
not: the adapter contract promises no others on the worker.

```mermaid
flowchart TD
  dwarf["dwarf: in force"] -->|"verbs"| adapter["adapter: in force"]
  adapter -->|"run"| agent["agent: in force"]
  fences["some fences: in force"] -.->|"refuse"| agent
  other["other fences: not yet"] ~~~ fences
  agent -->|"calls"| work["work: in force"]
  agent -->|"output"| shim["saga-adapter: in force"]
  shim --> saga["saga: in force"]
```

Along the way a question only the operator can answer becomes an [ask](docs/glossary.md): it is mailed
with a stated default and pauses the bead it concerns until it is answered. Standing rules the operator
has stated are kept as [statutes](docs/glossary.md) and shown to every session when they apply.

## What it is made of

```mermaid
%%{init: {"flowchart": {"nodeSpacing": 10, "rankSpacing": 30}}}%%
flowchart TD
  units["Transient units"] --> broker["Message broker"]
  scheduler["Scheduler"] --> mail["Mail"]
  watchdog["Watchdog"] -->|"restart"| scheduler
  scheduler -->|"starts"| units
  scheduler --> server["Store server"]
  loom["loom"] --> server
  cockpit["Cockpit"] -->|"attach"| concierge["Concierge"]
  cockpit --> server
  concierge --> mail
  loom --> scheduler
  watchdog --> broker
  mail --> server
  concierge --> server
  server --> broker
  cockpit <--> broker
  units --> server
  cockpit --> mail
  server --> control[("Control store")]
  server --> planning[("Planning store")]
  broker --> loom
  broker --> concierge
  scheduler <--> broker
  scheduler -->|"ops document"| cockpit
```

- **The scheduler**, `spira-runtime serve`: one long-running process that hosts every periodic and
  event-driven job of the loop and starts the heavy work (dwarves, gates, round passes) as transient units.
  Its reads and effects run in source and worker programs, its children, over local sockets.
- **The store server**, `spira-lc serve`: the only writer of work state. It applies fixed state machines to
  the [control store](docs/glossary.md), a revisioned key-value store in one SQLite file.
- **The [planning store](docs/glossary.md)**: a Dolt SQL server that holds bead content, reached only
  through the store server.
- **The message broker**: `mosquitto` on a local socket, carrying [topics](docs/glossary.md) that tell
  sessions a fact when it becomes true; one subscriber process, `spira-sub`, per subscribing session.
- **The operator's surfaces**: the [cockpit](docs/glossary.md) (a terminal layout), the
  [Concierge](docs/glossary.md) (the operator's own long-lived agent session), maildir mailboxes, and
  `loom`, a read-only web view.
- **The watchdog**: a small program on a timer, outside the loop, that restarts the scheduler when it is
  absent or wedged. A metrics and log stack runs beside all of this.

[Architecture](docs/architecture.md) describes each process, the two stores and what survives a restart.

## What it needs

- Linux with a systemd user manager for the account that owns the installation. The harness is a set of
  user-level units, apart from two optional system units that a separate root run of the installer adds: the
  process-start counter, and the store server under a user of its own.
- `nix`, which supplies the next group. The installer builds `spira-env` with it.

Who supplies a program and how much the harness needs it are separate questions. Every program has one
supplier:

- **`spira-env`** supplies these. `flake.nix` defines it, pinned to a single nixpkgs revision, and every
  unit and dwarf session puts it on `PATH`: `git`, `python3`, `tmux`, `flock` and `ionice` (util-linux),
  `tar`, `gunzip`, `timeout`, `nice` and `stty` (coreutils), `hostname`, `dolt`, `duckdb`, `mosquitto`,
  `gh`, `jq`, `zstd`, `sccache`, `cargo-nextest`, `aws`, `inotifywait`,
  `node`, `openssl`, `rust-code-analysis-cli`, `shellcheck`, `dash`, `actionlint`, `mold`, `eu-stack`, `clang`,
  `readelf`, `terraform` and the `docker` client.
  Tailscale is opt-in: where `spira.tailscale` is true, install links `spira-env-tailscale`, which adds the
  pinned `tailscale`.
- **The host** supplies only what `nix` cannot, besides Linux, its systemd user manager and `nix` above.
  `spira-config deps provided host` prints the programs `deps.toml` marks this way.
  - `/bin/bash` and `/usr/bin/env`: shebangs and the harness reach them by absolute path.
  - `claude`, the agent client that dwarves and the Concierge run: its vendor installs and updates it.
  - systemd's `journalctl` and `systemd-analyze`: they must match the running systemd.
  - The Rust toolchain (`rustup`, `cargo`, `rustc`, `rustfmt`), to build or test the harness: `rustup` installs the
    toolchain `rust-toolchain.toml` pins.
  - `podman`, where the metrics stack is configured (`spira.metrics_data` is set) and the container backend is
    `podman`: the stack's units run it, and `doctor` fails without it. With `docker` they run the Docker client.
  - For development, `bwrap` and `podman`.
  - Where AppArmor restricts user namespaces, only the binaries its profiles name may create them, and a
    `/nix/store` copy of `bwrap` or `podman` has no profile.
- **Test fixtures only:** `flake.nix`'s separate `spira-dev-env` supplies `bd`. `bd-embedded` is a CGO build
  of `bd` that you put on `PATH` under that name, and `bdsim` is built from this tree.

`spira/deps.toml` gives each program a tier saying how much it is needed. Without a `runtime` program the
loop cannot run: `git`, `dolt`, `duckdb`, `mosquitto`, `flock`, `tar`, `gunzip` and `python3`. An
`optional` one, such as `gh`, `tmux`, `jq`, `openssl`, `shellcheck` or `claude`, turns off or degrades a
feature when missing.

`spira-config deps list [tier]` prints the whole list, and `doctor` checks that all of it is in order.

## Getting started

The repository holds no prebuilt programs. A first install starts from a checkout
with the Rust toolchain, or from a release tarball built from one. The first two commands below compile the
workspace and package it as `./spira-<UTC timestamp>.tar.gz`; the `release` program they have just built is
`target/release/release`. With `<releases>` the directory that will hold releases:

```
cargo build --release --workspace
spira/build-tarball.sh build --workspace .
target/release/release install-tarball spira-<timestamp>.tar.gz --answers <answers file>
export SPIRA_TOML=<the path that command printed>
export SPIRA_RELEASE=<releases>/current
export PATH=<releases>/current/bin:<releases>/current/spira:$PATH
<releases>/current/bin/spira-install --dry-run   # prints what it would do
<releases>/current/bin/spira-install
ready.sh                                         # every row should pass
```

`install-tarball` needs neither an installed harness nor a configuration: it reads the key registry out of
the tarball, writes `spira.toml` from the answers file (the installation's name, the bead id prefix, the
home repository, its directories, and the metrics, alerting, review and container settings; the
[install guide](docs/install.md) lists all of them) and makes the unpacked release `current`. On a machine with no
checkout the same program is inside the tarball, at `spira-<timestamp>/bin/release`; unpack a copy into
scratch space and run it from there.

A machine that keeps building its own releases from a checkout uses the commit-named path afterwards:
`release build <commit>`, `release verify <sha>`, `release activate <sha>`. Once a release is installed,
`release` and `spira-config` are in `<releases>/current/bin`. Before one exists they are
`target/release/release` and `target/release/spira-config` from `make build`, run with `SPIRA_HOME` set to
the checkout's `spira` directory so that they find the key registry.

After that, register a repository (`spira-config repo add`), open the cockpit
(`<releases>/current/cockpit.sh`) and file a first bead (`bead.sh file "<title>" --for builder --repo <name>`,
which Skuld picks up first). The [install guide](docs/install.md)
covers each step, its flags, its refusals and upgrades; [operating](docs/operating.md) covers the days
after.

## Documentation

[docs/README.md](docs/README.md) is the index, with a reading order for each kind of reader.

| Document | Read it when |
|---|---|
| [Concepts](docs/concepts.md) | You are new and want the ideas (bead, dwarf, gate, round, release) in the order they build on each other. |
| [Architecture](docs/architecture.md) | You want to know which processes run, where state is kept, the path of one bead and what a failure does. |
| [Install](docs/install.md) | You are setting up a machine, registering a repository or upgrading. |
| [Installation notes](docs/installation-notes/) | You take published releases and need what a change asks of your installation. |
| [Operating](docs/operating.md) | You run an installed harness: seeing state, filing work, answering asks, stopping, rounds, alarms, backups. |
| [Development](docs/development.md) | You are changing the harness: building, tests, static fences, and recipes for common additions. |
| [Glossary](docs/glossary.md) | You met a term you do not know. |
| [Components](docs/README.md) | You need the mechanism of one area. Sixteen documents under `docs/components/`: fourteen group documents, each listing its members and linking their `README.md` where there is one, the task catalogue and the audit of forge reads. |

## Repository layout

The repository is one cargo workspace. Most top-level directories are crates, and not every one has a
`README.md`. Apart from `docs` and the dot-directories, each is a member of one group document, and a test
fails when such a top-level directory is in no group document's member list, so a new crate is added to its group's list in the same change.

| Group | Directories |
|---|---|
| [Foundations](docs/components/foundations.md) | `ports`, `system-paths`, `spira-provider-sdk`, `spira-test-support`, `testkit`, `spira-test-id`, `spira-otel`, `tsd`, `tsd-lifecycle-export`, `unit-run`, `proc-starts`, `unify` |
| [Configuration and releases](docs/components/configuration-and-releases.md) | `spira-config`, `install`, `release`, `skew`, `doctor`, `repo-contract` |
| [Stores](docs/components/stores.md) | `state-store`, `state-store-sqlite`, `spira-store`, `store-view`, `store-persist`, `loom`, `edda` |
| [Lifecycle](docs/components/lifecycle.md) | `lifecycle`, `spira-lc`, `lifecycle-guard`, `nonwork-pure` |
| [Runtime](docs/components/runtime.md) | `runtime`, `spira-runtime`, `watchdog`, `spira-ctrl`, `spira-world`, `decider`, `deciders`, `task-declaration`, `task-kernel`, `task-names`, `runtime-host`, `runtime-watchers`, `conditions`, `held-inputs`, `unit-model`, `pressure-topic`, `worker-host`, `worker-housekeeping`, `source-disk` |
| [Runtime tasks](docs/components/runtime-tasks.md) | No member list: the catalogue of the tasks `spira-runtime` hosts |
| [Dwarves and work](docs/components/dwarves-and-work.md) | `dwarf`, `work`, `spira-claim`, `sentinel`, `bead`, `habits`, `groomer`, `mender`, `pilgrimage`, `pilgrim-login`, `saga`, `saga-claude`, `saga-adapter`, `duty`, `bias-pure`, `examples` |
| [Gates and tests](docs/components/gates-and-tests.md) | `gate`, `gate-worker`, `gate-diag`, `testenv`, `test-registry`, `test-plan`, `spira-lint`, `source-reads`, `workspace-members` |
| [Rounds and landing](docs/components/rounds-and-landing.md) | `queue`, `batcher`, `batcher-cut`, `landing-pass`, `sift`, `rebase-stale`, `round-vm`, `sccache-dav`, `hel`, `forge`, `broker`, `batcher-pure`, `cut-limits`, `round-codes`, `worker-git` |
| [Detection and repair](docs/components/detection-and-repair.md) | `reconciler-engine`, `reconciler`, `reconciler-flow`, `desired-state`, `heimdall`, `czar-pass`, `strand`, `watchtower`, `watchd`, `incident`, `census`, `mimir-trigger`, `reclaim`, `alert-routes`, `desired-state-pure`, `incident-pure`, `reconciler-pure`, `source-host`, `source-reconciler`, `source-strand`, `source-tower`, `source-watchers`, `tower-readings`, `watcher-pure`, `watchtower-dues` |
| [Messaging and law](docs/components/messaging-and-law.md) | `spira-pub`, `spira-sub`, `mail`, `spira-submission`, `rule`, `statute-check`, `sop`, `source-submission` |
| [Cockpit](docs/components/cockpit.md) | `cockpit`, `cockpit-collect`, `ctx-meter`, `cr`, `margin-client`, `design-review`, `worker-surfaces` |
| [Intake](docs/components/intake.md) | `gh-intake`, `filings-collect`, `drafts`, `worker-github` |
| [Simulator](docs/components/simulator.md) | `sim/`, `spira/sim/` |
| [Scripts, units and workflows](docs/components/scripts-units-and-workflows.md) | `spira/`, `systemd/`, `.github/workflows/`, `tools/`, `.spira/`, `.config/` |
| [Forge reads](docs/components/forge-wakes.md) | No member list: an audit of the forge reads and what announces each |

At the root, `Cargo.toml` defines the workspace, `flake.nix` pins the external tools, `rust-toolchain.toml`
pins the compiler, `gate.steps` defines this repository's gate, `Makefile` holds the `build`
target, `spira.toml.example` shows the configuration document, and `cockpit.sh`, `concierge.sh` and
`rule.sh` are the three launchers. `docs` holds the documentation.

## Changing the harness

A change to the harness is work like any other: file a bead against this repository and let a builder
dwarf take it, or work by hand on a branch. The repository carries mechanism (rules, guards, the reason a
check refuses) and no inventory: no repository name, host, person or path of the installation that runs it,
which the `inventory` lint rule enforces. Tests run inside the test sandbox or a container, never directly
against the host's installation. [Development](docs/development.md) has the rules and the recipes.

## Licence

Spira is licensed under the [Apache License 2.0](LICENSE); the copyright holder is named in [NOTICE](NOTICE). The licence applies from the first release cut after it landed. The published tags `spira-0.1.13` and earlier are not moved or re-cut. Every release tarball carries `LICENSE` and `NOTICE`.
