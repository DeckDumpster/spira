# Scripts, units and workflows

The harness is a set of Rust programs, and three things that are not Rust hold those programs together.
The **shell layer** under `spira/` gives each program its configuration and gives callers a stable name to
run. The **unit templates** under `systemd/` decide which programs run all the time, which run on a timer
and which run only when asked. The **CI workflows** under `.github/workflows/` repeat the local gate on a
clean machine and turn a commit that passed into a published release. A handful of files at the top of the
repository tie these to the build.

This document describes how those parts fit around the Rust programs. It does not describe the programs
themselves.

## The main flow

**1. A unit starts a program with a fixed `PATH`.** Each unit template sets `PATH` to
`<release>/bin:<release>/spira:<tool environment>:...` and sets `SPIRA_TOML` to the operator's config file.
Nothing is inherited from the login shell. A program therefore finds every other program, and every script,
by bare name, and all of them belong to one release.

**2. A script resolves configuration by asking a binary.** A script sources `spira/conf.sh`. That file
refuses unless `SPIRA_TOML` names an existing file and `spira-config` is on `PATH`; it then evaluates the
output of `spira-config resolve` and exports the result. The set of legal keys is the directory
`spira/conf.d/`, one file per key, which `spira-config` also reads at run time. Shell and Rust therefore
read one registry.

**3. A shim hands over to the binary.** Many scripts (`gate.sh`, `gate-diag.sh`,
`incident.sh`, `bead.sh`, `loom.sh`, `rule.sh`, `concierge.sh`) do nothing but source `conf.sh` and run the binary of the
same name. They exist so that callers, runes and the repository map can name one path that does not change
when the implementation does. A shim exits 75 when its binary is not on `PATH`; callers read 75 as "no
verdict", never as a failure of the work.

**4. The scheduler starts the on-demand units.** `spira-runtime serve` runs as an enabled service and hosts
the loop's tasks. Two of those tasks start oneshot units when their target has drifted: `cockpit.ensure`
starts `cockpit-ensure.service` and `concierge.ensure` starts `concierge.service`. Only three timers exist
outside the scheduler: `lc-backup.timer` and `lc-backup-drill.timer` for the store backup and its restore
drill, and `spira-watchdog.timer` for the watchdog that restarts the scheduler itself.

**5. A branch is judged by the tree's own gate.** The `gate` binary reads `gate.steps` from the merged tree
and runs its steps as one `&&` chain. Several steps are shell fences from `spira/`. The same step list
produces the rows a dwarf runs before submitting, and the CI gate runs the same lints and the same suites.

**6. A release is cut on purpose.** The daily acceptance workflow tests the published main branch and
never cuts. `release.sh cut --dispatch` asks the gate workflow to cut a tag; the release workflow builds the tarball and creates a draft;
the acceptance workflow installs that draft on a clean machine and publishes it on a pass or retracts it on
a failure. On the operator's host, `deploy.sh` then puts it in force: it downloads the tarball,
checks the store's layout, drains the world, runs `release install-tarball --skip-restart` (unpack and
move the `current` link), re-renders and restarts the units with `units-install`, resumes the world, and rolls back to the
previous release when `world status`, `skew check` or `doctor` fails. It does not call `release verify` or
`release activate`.

## Members

| Member | One line | Document |
|---|---|---|
| `spira/` | Shell scripts, hooks, the config key registry and run-time data files. | [spira/README.md](../../spira/README.md) |
| `systemd/` | Unit templates and three rendered config files. | [systemd/README.md](../../systemd/README.md) |
| `.github/workflows/` | Six CI workflows and one composite action. | this document |
| `tools/` | The test sandbox runner and recorded fixtures. | this document |

The files at the top of the repository (`Makefile`, `flake.nix`, `gate.steps`, the three launchers) and the directories `.spira/` and `.config/` are described below.

## Top-level files

### `Makefile`

One target, which refuses when `cargo` is not on `PATH`.

| Target | Runs | Called by |
|---|---|---|
| `build` | `cargo build --release --workspace` | `spira/build.sh`, `spira/build-fence.sh` |

### `flake.nix`

The flake pins the third-party tools the harness runs to one nixpkgs revision. It defines two packages.
`spira-env` is the tool environment a host installs and that units put on `PATH`: the SQL server, the
message broker, DuckDB, `gh`, `jq`, the compiler cache, the test runner, the linker and others.
`spira-dev-env` carries the bead CLI that only test fixtures use. `spira/deps.toml` marks the
programs the environment provides, and `doctor` flags one that resolves from anywhere else.

### `gate.steps`

The gate definition of this repository, read by the `gate` binary from the tree under judgement. One
directive per line.

| Directive | Meaning |
|---|---|
| `step <command>` | One element of the `&&` chain, in file order. |
| `bin <VAR> <package>` | Build that package from the tree before any step and pass its path as `$VAR`, so a branch that changes the tool is judged by its own build. |
| `own <path>` | A change to this path enters a round only after its own gate certified it. |

The steps, in order: `spira/lint-staged.sh` running the tree's `spira-lint`; the tree's `lifecycle-guard`;
`spira/build-fence.sh`; `gate fixture-config`; `spira/round-image-preflight.sh`;
`spira/ci-spill-guard.sh`; `spira/workflow-syntax.sh`, which runs `actionlint` over every workflow file and refuses what GitHub would refuse to parse (a context unavailable where it is used, an unknown context, an unclosed expression, a misplaced key), naming file and line, and says it did not run while the active release does not yet supply `actionlint`; and `spira/boundary.sh check`. Each fence prints a
line `fence: <name> checked <n> <unit>` with a non-zero count, so a fence that examined nothing is visible.

### `rule.sh`

Shim for the `rule` binary, which enacts, amends, retires and lists statutes. It sources `spira/conf.sh` and
runs `rule --home <spira dir>` with its own path kept as the process name. The Concierge session and the
runes name it.

### `cockpit.sh`

The one command that makes the cockpit exist. The cockpit is the operator's terminal layout. The script
checks whether the layout is intact, then runs `layout ensure` to heal an intact one or `rebuild` to create
one from nothing, starts the Concierge session, and attaches the operator. `status` reports and changes
nothing; `resume` first lifts a drain left by a planned reboot; `--force` clears a wedged terminal server;
`--no-attach` repairs only.

### `concierge.sh`

Launches and manages the Concierge: the single interactive agent session the operator talks to, in its own
terminal-multiplexer server. The script is a shim over the [`concierge`](../../concierge/README.md)
program. It renders the session's system prompt from the Concierge rune and the statute
book, writes the session settings that register two pre-tool hooks
(`spira/hooks/concierge-raw-pr-fence.sh` and `spira/hooks/statute-check-hook.sh`, which is also the
post-compact and stop hook) and enable the
`spira-sub` channel plugin, and starts the agent client.

| Verb | Effect |
|---|---|
| `start` | Launch the session if absent; converge it if running. Idempotent. |
| `here` | `start`, then attach. Used by the cockpit's session pane. |
| `attach` | Attach to the running session. |
| `brief` | Render the system prompt and print its path. |
| `status` | Say whether it is up. |
| `wake "<text>"` | One attempt to type a prompt into the session; exits 75 when the input line is busy. |
| `stop` | End the session and wait until its client has ended; exits 1 when it does not. |

`start` refuses when `SPIRA_RELEASE` is unset, which is why it is started from `concierge.service`.

### `.spira/`

Three files that describe this repository to the harness's own checking tools.

| File | Content | Read by |
|---|---|---|
| `checks.toml` | `[[check]]` rows a dwarf runs before submitting: `clippy --fix` over the affected crates, `format` (applies the declared formatter to the files the branch changed), `plain-build` (`spira/build-fence.sh`) and `gate lint-run`. A row with `--fix` runs first and `work` commits what it changed. Each has a command and a time budget. The fences of `gate.steps` are added to these rows by `work`, not listed here. | `work` |
| `format.toml` | The formatter the repository declares: a `glob` and the `run` command (`cargo fmt --all` at the pinned toolchain). `spira/format-apply.sh` applies it to the staged files in the pre-commit hook and, as the `format` row, to the files a branch changed; a repository without the file commits as staged. | `spira/hooks/pre-commit`, `work` |
| `habits.toml` | `[[habit]]` rows run per edited file by glob (a complexity measure, `shellcheck`, traceability). | `habits` |

### `.config/`

`nextest.toml` configures the test runner: a test is terminated after two slow periods, with a longer period
for integration tests.

### `tools/`

| Path | What it is | Used by |
|---|---|---|
| `tools/test-sandbox/runner` | Runs a command once inside a `bwrap` sandbox with a read-only root, empty temporary and home directories, a cleared environment and no network, so tests cannot see the caller's installation. Refuses to run a test binary outside the sandbox, and refuses entirely without `bwrap`. | `testenv`, `spira/unit-tests.sh`, `.cargo/config.toml` |
| `tools/test-sandbox/cargo-config.toml` | The cargo config bound over the workspace's inside the sandbox, without a target runner. | `runner` |
| `tools/lc-parity/goldens/` | Recorded argument, output and exit-code files for lifecycle store verbs. | `spira-lc` tests |

## Workflows

Three workflows (`gate.yml`, `acceptance.yml`, `acceptance-daily.yml`) run jobs on a machine that is created for the run and destroyed afterwards, through an
external provision and teardown action. `uses:` cannot take an expression, so a clone replaces those
references or points `runs-on` at its own runner. A pull request from a fork receives no secrets and cannot
provision.

The composite action `.github/actions/release-toolchain` installs the Rust version named in
`rust-toolchain.toml`, asserts it, and makes `nix` available. Every workflow that builds a tarball uses it.

### `gate.yml`

**Triggers.** A pull request against `main` (including its close, which only cancels the running gate); a
push to `main`; a merge-group event; a manual dispatch with optional `suites`, `cut` and `sha` inputs.

**Jobs.** `select` derives the suite list: the tree's suite corpus for a pull request,
nothing for a push. `build` compiles the binaries. `provision` creates the machine. `suites` stages the
build as a release, installs host dependencies with `spira/runner-deps.sh`, pulls the test image, runs the
`spira-lint` rules, runs the suites through `testenv`, retries reds once with
`spira/gate-retry.sh` and prints diagnostics with `spira/gate-diag.sh`. `gate` reduces the others to one
verdict. `teardown` always runs. A dispatch with `cut` set runs `cut`, `release`, `acceptance`, then
`publish` or `rehearse`, and `retract`. `cut` chooses a candidate number and makes nothing on the forge;
`release` calls `release.yml` to build and check the tarball for that number; `acceptance` calls
`acceptance.yml` on that tarball; `publish` makes the numbered annotated tag and the published release from
that same file, only on `main` and only after acceptance passed, and records the PASS note on the tag.
`retract` removes whatever `publish` made when it failed or was cancelled. From any other ref the same jobs
run as a rehearsal: `rehearse` prints the version, commit and asset it would publish and writes nothing. The
concurrency group `release-cut` admits one cut on `main` at a time, from choosing a number to publishing it.

**What it proves.** That a branch passes the same lints and suites as the local gate, on a machine with no
history. An empty selection passes. A provision failure exits 75: the branch was not tested, which is not
the same as failing. A push to `main` selects nothing, because the pushed commit already carries a green
run from when it was a pull-request head. On `main` the `cut` job proves, before choosing a number with `spira/release.sh cut --plan`,
that the commit has a green gate check from a run that tested a non-empty suite list. A release number is
one past the highest published release: a tag without a published release, a draft and a failed cut count
for nothing.

### `testenv-image.yml`

**Triggers.** Every push to `main`, every pull request, manual dispatch.

**Jobs.** `tag` builds or restores the `testenv` driver and computes the image tag, which is a hash of the
image's build inputs. `publish` asks the registry whether that tag exists and builds and pushes only when it
does not.

**What it proves.** That the image the gate will ask for exists before the gate asks. There is no path
filter: the tag is computed by the same function the gate calls, so the two cannot disagree.

### `release.yml`

**Triggers.** Called by `gate.yml`'s `release` job with a candidate version and a commit. It has no push
trigger.

**Jobs.** `release` checks out the commit, builds with the pinned toolchain, assembles the tarball named for
the version with `spira/build-tarball.sh`, checks it carries the licence files, names the published Testenv
fixture, and uploads the tarball as a run artifact. `gate.yml`'s `publish` job writes the body with
`spira/release-notes.sh` (cut to the forge body limit, with a count of items left out and a compare link).

**What it proves.** That the commit builds with the pinned toolchain and yields a tarball. It makes no tag,
release or draft.

### `release-dry.yml`

**Triggers.** A pull request that touches the release workflows, the toolchain action, the tarball scripts,
the flake or the toolchain pin.

**Jobs.** `tarball` builds the workspace and the tarball on a fresh hosted runner and asserts the mail
client is inside it.

**What it proves.** That a change to the release build path still produces a tarball, at review time rather
than at release time.

### `acceptance.yml`

**Triggers.** Called by `gate.yml`'s `acceptance` job with the candidate's artifact; a manual dispatch naming
an existing release's tag. No tag push fires it.

**Jobs.** `provision` creates the machine. `acceptance` stages `release` from the tarball under test (the
run's artifact, or the named release's asset), installs the stand-in agent and client
(`spira/acceptance-agent.sh`, `spira/acceptance-claude-stub.sh`), and runs
`release smoke --tarball` from that tarball's own binary. `teardown` always runs. It makes no tag, release
or draft and deletes none.

**What it proves.** That the release installs on a clean machine and carries one bead from call to landing
with no model credential. A cut's verdict is in the run (summary, annotations, forensics artifact) and, on a
PASS, becomes the git note on the tag `publish` makes; a manual run records its verdict as the note on the
named tag.

### `acceptance-daily.yml`

**Triggers.** A daily schedule; manual dispatch.

**Jobs.** `acceptance` builds a tarball from the checked-out commit and runs `release smoke`.
`stale-drafts` runs `spira/stale-drafts.sh` and
fails when a draft release is more than a day old. `teardown` always runs.

**What it proves.** That the current main branch installs and runs from nothing, every day, without cutting
anything when it does not. A red run creates no tag, release or note.

## Contracts with the other groups

**What this group needs.**

- From [configuration and releases](configuration-and-releases.md): `spira-config` on `PATH` with the verbs
  `resolve`, `env-bootstrap`, `set` and `unset`; the `release` binary for `verify`, `activate`,
  `config-stage`, `acceptance` and `session-hook install`; and `install`, which renders the unit templates
  and decides which a host gets.
- From [gates and tests](gates-and-tests.md): the binaries the shims run (`gate`, `gate-diag`),
  and `testenv` to run suites in the container.
- From [runtime](runtime.md) and [runtime tasks](runtime-tasks.md): the scheduler, which starts the
  on-demand units.
- From [stores](stores.md): `spira-lc` and `store-persist`, which the store units run directly.

**What this group offers.**

- A stable name for each entry point. Callers, runes and the repository map name `gate.sh` or `bead.sh`
  and are unaffected when the logic behind it moves.
- One registry of configuration keys, `spira/conf.d/`, read by both shell and Rust.
- The data files Rust programs read at run time: `deps.toml`, `doors.toml`, `watchers`, `statute-guards`,
  `mend-fences`.
- The hooks that bind a session: git hooks in every dwarf worktree, and pre-tool and post-tool hooks in
  dwarf and Concierge sessions (see [dwarves and work](dwarves-and-work.md) and
  [messaging and law](messaging-and-law.md)).
- The exit-code convention the gate relies on: 0 pass, 1 the change is at fault, 75 no verdict, 77 skipped.

## How it fails

| Symptom | Cause | What clears it |
|---|---|---|
| `spira: SPIRA_TOML is not set to an existing spira.toml` | A script was run outside a unit or launcher. | Set `SPIRA_TOML`, or start the script from its unit. |
| `spira: spira-config not found on PATH` | `PATH` does not include a release. | Run through the unit, whose `PATH` names the release. |
| `<name>: <name> is not on PATH ... refusing`, exit 75 | A shim found no binary. | Same as above; the caller treats it as no verdict. |
| `conf-gen.sh failed to regenerate` | The key registry is missing or empty. | Restore `spira/conf.d/`. |
| A gate run ends with no verdict after `gate: provision failed` | The CI machine was never created. | Re-run; the branch was not tested. |
| A unit sits in the failed state | It hit its start limit. | Read its log under `<run>`; `systemctl --user reset-failed` then start it. |
