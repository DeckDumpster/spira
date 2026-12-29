# Configuration and releases

This group decides what the harness is on a given machine: which settings it runs with, which build of its
own code it runs, which systemd units exist, and whether all of that is in order. Seven crates share the work.
`spira-config` holds the settings. `release` turns a commit into an immutable directory and switches the
machine to it. `install` puts units, a database and hooks on a machine. `doctor` and `skew` are the two
checks an operator or the scheduler runs to see that the result is healthy and current. `repo-contract`
applies the same idea to the repositories the harness works on: it checks what each one declares.
`relocate` moves an installation to another machine through its off-box backup.

Everything else in the harness depends on this group for two facts: the value of a configuration key, and
the path of a program in the release in force.

## The pieces and their words

A few terms recur across the seven crates.

| Term | Meaning |
|---|---|
| Configuration spec | The value of `SPIRA_TOML`: one `spira.toml`, or several layers joined by `:` where later layers override. |
| Registry | The directory of one-file-per-key declarations, `<release>/spira/conf.d` and `conf.toml.d`. A key no file declares does not exist. |
| Instance | A named installation on a machine (`prod` by default). Units carry the instance in their name. |
| Release | The directory `<releases>/<sha>`: one commit's programs, scripts and unit templates, read-only. |
| `current` | The symlink `<releases>/current` naming the release in force. |
| `MANIFEST` | The file in a release that records its commit and a checksum per file. |
| Tool environment | The pinned set of external programs built from the release's `flake.nix`, linked under the user's home. |
| Launcher `PATH` | `<release>/bin`, `<release>/spira`, the tool environment, the system directories. Every unit and child gets exactly this. |
| Config delta | The statement, carried in the source tree, of which keys a commit adds, removes or renames. |
| Repo map | A generated text mirror of the `[repo.*]` tables for shell readers. |

## Main flow: from nothing to a running harness

1. **A release arrives.** On a machine with a checkout, `release build <commit>` exports the commit,
   compiles it and writes `<releases>/<sha>` with its `MANIFEST`. On a machine without one,
   `release install-tarball` unpacks a published tarball into the same shape.

2. **A configuration exists.** `spira-config init` (called by the installer, or by `install-tarball` on a
   fresh machine) writes the first `spira.toml` from a handful of answers plus the registered defaults. A
   key's value is what the document declares: an environment variable of the same name does not override
   it, and an undeclared key is refused rather than defaulted. The environment only says which document to
   read (`SPIRA_TOML`) and where the harness is (`SPIRA_HOME` or `SPIRA_RELEASE`). The few computed
   exceptions are listed in the [`spira-config` README](../../spira-config/README.md). A later release
   rewrites a declared value only for a key nobody set (see "Stage the configuration" below).

3. **The installer runs.** `spira-install` requires `SPIRA_TOML` and `SPIRA_RELEASE`. It runs `doctor` as a
   preflight, checks for collisions with other installations, creates the database, and hands unit work to
   its own `install_units`: build the manifest of units for this instance, render each template with values
   from `spira-config`, write the files, and enable or start each unit according to a fixed decision table.
   It then installs hooks through `release session-hook` and `release intake`, and verifies readiness.

4. **The harness runs from the release.** Every unit's `ExecStart=` points into the release and its `PATH`
   is the launcher `PATH`. Each program reads keys with `spira_config::process::cfg` and finds sibling
   programs with `spira_config::release_env::tool`.

## Main flow: changing the running harness

Where `spira.home_repo_ships_release` is `false`, a landing in the Home repository starts none of these steps: the runtime in force changes only by `release import`, `release verify` and `release activate`.

1. **Build and verify.** `release build` records the release as `cut`; `release verify` checks the tree
   against its `MANIFEST`, checks the templates' programs exist, and runs the release's own pre-activation
   script. Passing records `accepted`.

2. **Stage the configuration.** The new release may add or drop keys. `release` reads the tree's config
   delta (maintained with `spira-config retire` and hand-written fragments) and resolves configuration
   against the new release's registry with the delta applied in scratch layers. `release config-stage`
   exposes the same staged spec to gates and rounds that test a tree before it is released.

   A shipped default follows the release for every key neither the operator nor install wrote: `activate`,
   and `install-tarball` over an existing release, give such a key the new release's literal default, and
   name each key they keep back whose default moved. Nothing in this refuses the change of release. The
   rule is in the [`release` README](../../release/README.md#shipped-defaults).

3. **Activate.** `release activate <sha>` hands over to the new release's own `release` program. Before
   `current` moves it applies the hotfix rule, writes added keys into `spira.toml`, checks the tree against
   its `MANIFEST`, renders every installed unit against the new release, builds the tool environment and
   writes the changed unit files. When the saga version changes it drains the world first, and refuses if
   running sessions do not finish. It then swaps `current`, reloads systemd, and runs the new release's
   `unit-ensure` to install units that are new. It restarts the services whose inputs changed (the store
   server first), waits for them, and checks the store answers reads. Any failure after the swap restores
   the tool environment, unit files, `current`, the configuration and the restarted units. Success records
   `activated`, publishes `release/active` and clears the held alarms on the release's retired list
   (`spira/retired-alarms`).

4. **Check.** `doctor` reports health. `skew check` reports whether the activated release is the latest;
   `units-install --diff` reports whether installed units still match the templates.

5. **Keep current.** The scheduler's skew task and the landing pass call `skew refresh`, which in release
   mode runs build, verify and activate for a new tip of the landing ref. For a repository that lands
   through `queue.local`, refresh only compares and raises a finding, because landing itself deploys.

6. **Undo.** `release rollback` returns to the previous entry in the activation history and reverses the
   config delta.

## Members

| Crate | What it is | Document |
|---|---|---|
| `spira-config` | The configuration document, the key registry, resolution, the repository registry, and shared rule modules. | [README](../../spira-config/README.md) |
| `install` | The installer and the unit renderer: `spira-install`, `units-install`, `unit-ensure`. | [README](../../install/README.md) |
| `release` | Build, verify, activate, roll back and prune releases; the acceptance run. | [README](../../release/README.md) |
| `skew` | Is the running release current, do units match, and the fence against vendored copies. | [README](../../skew/README.md) |
| `doctor` | The health report. | [README](../../doctor/README.md) |
| `repo-contract` | What a worked-on repository must declare, checked and scaffolded. | [README](../../repo-contract/README.md) |
| `relocate` | `spira-move`: sends what only this machine holds to the off-box backup, and brings an installation up from it on another machine. | [README](../../relocate/README.md) |

## Files outside the crates that this group reads

| File | Role |
|---|---|
| `spira.toml.example` | A sample document showing the four table kinds. |
| `spira/conf.d/`, `spira/conf.toml.d/` | The registry. |
| `spira/deps.toml` | Every external program the harness invokes, with a tier (`runtime`, `optional`, `operator`, `dev`, `release`), a purpose and a version probe. `doctor`, `release verify` and `spira-config deps` read it. |
| `spira/config-delta.toml`, `spira/config-delta.d/` | The config delta. |
| `spira/boundary` | A table of which repository owns each path of the harness, rendered into other documents by a script. No crate in this group parses it. |
| `systemd/*.service`, `*.timer` | Unit templates with `@KEY@` placeholders, rendered by `install` and by `release activate`. |
| `flake.nix`, `flake.lock` | The pinned tool environment. |
| `repo-contract/tools.toml` | The table `repo-contract scaffold` uses to build a repository's flake. |

## Invariants the group holds

- A program reads configuration only through `spira-config`. A key that is not registered, or not declared
  in the document, is a refusal and never a silent default. The environment does not override the document.
- A release is never changed after it is built. A fault in one is fixed by building another.
- `current` moves only by an atomic rename, and only `release` moves it.
- A unit file is a pure function of its template and the configuration; rendering twice gives equal bytes.
- Activation either completes or restores the previous release, units and configuration.
- Checks (`doctor`, `skew check`, `repo-contract check`) change nothing, and distinguish "a finding" from
  "could not check" in their exit codes.

## Contracts with other groups

What this group needs:

| From | What |
|---|---|
| [Foundations](foundations.md) | System path constants, the test kit, and telemetry for one-shot programs. |
| [Stores](stores.md) | The lifecycle store client, used by the installer to create the database and by `release activate` to check reads after a restart. |
| [Runtime](runtime.md) | The scheduler's control socket, so a configuration change can be reported as taken or not; unit state queries. |
| [Messaging and law](messaging-and-law.md) | The mail program, for the operator's mailbox at install and for `skew` escalations; the broker, for `release/active`. |
| [Gates and tests](gates-and-tests.md) | The check-row parser `repo-contract` uses, and the forge client for workflow names. |
| [Scripts, units and workflows](scripts-units-and-workflows.md) | The unit templates, the build, pre-activation, readiness and seed scripts, and the release and acceptance workflows. |

What this group offers:

| To | What |
|---|---|
| Every group | `process::cfg` for keys, `release_env::tool` for programs, `bounded` for subprocess deadlines, the repository registry. |
| [Runtime tasks](runtime-tasks.md) | The `skew` library for the scheduled currency check; `install`'s drift checks. |
| [Dwarves and work](dwarves-and-work.md) | `repo-contract check` and the development-shell environment for `work`; rune and roster lookups; build-directory leases. |
| [Gates and tests](gates-and-tests.md) | `skew foreign` as a gate fence; `release config-stage` so a tree is tested under its own keys; admission pools. |
| [Rounds and landing](rounds-and-landing.md) | `skew refresh` after a landing; `round-recert`; landing refs and publish targets. |
| [Detection and repair](detection-and-repair.md) | `doctor`'s individual checks as library functions; `release status` for the hotfix state. |
| [Cockpit](cockpit.md) | `release status --json` and the install drift checks for display. |

For installing a machine step by step see [install](../install.md); for day-to-day use of `release`,
`doctor` and `skew` see [operating](../operating.md).
