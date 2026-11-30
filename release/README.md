# release

`release` builds, checks, activates and rolls back releases of the harness. A release is an immutable
directory holding one commit's programs, scripts and unit templates; the running harness is whichever
release the `current` symlink names. Running from a release rather than a checkout means a merge changes
nothing until someone activates it, and a bad activation can be undone. The landing pass, the `skew` check
and the deploy scripts call this program; it calls `git` and `cargo` to build, `systemctl` to restart units,
`spira-config` for values, and the new release's own `unit-ensure` and `spira-install --channel-plugin`.

## Interface

### Programs

`release` and `round-recert`. Every `release` verb accepts `--releases D` and `--run D`; without them the
directories come from `SPIRA_RELEASES` and `SPIRA_RUN`. Exit codes are 0 for success, 1 for failure and 2
for a usage error.

| Verb | What it does |
|---|---|
| `build <commit> [--repo R] [--target-dir T \| --bin-dir D]` | Builds `<releases>/<sha>` and prints the sha. |
| `verify <sha> [--no-pre-activate]` | Checks a built release and reports every failure. |
| `activate <sha> [--hotfix <reason>] [--landed-ref REF] [--settle S] [--drain-wait S] [--read-limit-ms MS] [--warm-wait S]` | Makes the release current and restarts what changed. |
| `rollback [--settle S] [--drain-wait S]` | Returns to the previous activation. |
| `status [--json]` | Prints the current and previous release and any standing hotfix. |
| `prune [--keep N]` | Deletes old releases. |
| `install-tarball <tarball> [--answers F] [--dry-run] [--skip-restart]` | Unpacks a published tarball as a release and makes it current. |
| `config-stage <tree>` | Prints a `SPIRA_TOML` spec in which a source tree's config delta is applied in scratch layers. |
| `fold-delta <tree>` | Folds a tree's delta fragments into its base delta file. |
| `session-hook install\|status\|uninstall\|prune <substring>` | Manages the agent client's session-start hook and status line. |
| `intake install\|status\|uninstall` | Wires failing units to the incident script. |
| `acceptance <tag> --scratch-repo <path> [...]` | Runs the acceptance test of a published release. |
| `vm-repro <bead-id> [--suites a,b] [--deadline S]` | Reruns a round member's build-then-test sequence on the host. |

`round-recert --batch <id> --repo <repo>` runs one certify-then-land pass of an open round in a transient
user unit, so the pass survives a restart of its caller.

### Library

Other crates link `release` for the manifest check, the unit mapping in `units`, the release state records
in `machine`, and `activate::status`.

### Keys and topics

Through `spira-config`: `SPIRA_RELEASES`, `SPIRA_RUN`, `SPIRA_RELEASES_KEEP`, `SPIRA_CLIENT_SETTINGS`,
`SPIRA_ALERT_GLOB`, `SPIRA_NIX_PROFILE_BIN`. From the environment directly, neither being
a registered key: `SPIRA_UNIT_DIR` and `SPIRA_SYSTEMCTL_RELOAD` (the unit manager is reloaded unless it is
`0`).

`SPIRA_HOTFIX_ALERT_HOURS` is resolved by `Config::hotfix_alert_hours` in three steps, the first that
applies winning: the environment variable `SPIRA_HOTFIX_ALERT_HOURS`; then `spira.hotfix_alert_hours` in
the config document, a document-only key registered under `spira/conf.toml.d/`; then the default, 4. A
value that is not a whole number of at least 1 is refused in either place.

A successful activation publishes the message `release/active` with `{sha, at, restarted}`. A failure to
publish is a warning.

## State it owns

- `<releases>/<sha>/`: the release tree, read-only once built. `bin/` holds the programs, `spira/` the
  scripts and registry, `systemd/` the unit templates, `model-bin/` the programs a model may call.
- `<releases>/<sha>/MANIFEST`: header lines `commit`, `built`, `repo`, `release-repo`, then one SHA-256 line
  per file.
- `<releases>/current`: a symlink to the release in force, replaced atomically by rename.
- `<run>/release/`: `history` (the stack of activations, at most 50), the `hotfix` record, saved config
  deltas for undo, and `machine/<sha>.json` (the state record of each release:
  `{sha, events: [{to, reason, at, restarted?}]}`).
- Scratch directories `<releases>/.stage-<sha>-<pid>` during a build, removed by `prune` if orphaned.

## How it works

### Release states

Each release moves through recorded states. An illegal move is refused with
`release <sha> is <from>; it cannot become <to> (<reason>)`.

| From | To | When |
|---|---|---|
| (none) | `cut` | `build` finishes. |
| `cut` | `accepted` | `verify` passes. |
| `accepted` | `published` | `activate` starts. |
| `published` | `activated` | `activate` succeeds. |
| `published`, `activated` | `rolled_back` | An activation is undone. |
| `rolled_back` | `published` | The release is activated again. |

### Build

`build` resolves the commit to a 40-character sha. An existing `<releases>/<sha>` is never rebuilt. Otherwise
it exports the commit with `git archive` into a stage directory, refuses a tree that tracks files the
release itself must create (`MANIFEST` header names, `bin/`, `model-bin/`), and compiles the workspace (or
copies from `--bin-dir`). Exactly the workspace's declared programs are copied into `bin/`; a missing one is
refused. It then links compatibility names from `spira/deps.toml`, links `model-bin/`, writes the registry
index, refuses any program name that would shadow one in the system directories, writes `MANIFEST`, marks
the tree read-only and renames the stage directory into place. The rename is the moment the release exists.

The stage directory is inside the releases directory so that the final step is a rename on one filesystem; a
failure at any earlier step removes the stage, so nothing partial is ever named by a sha. With `--bin-dir` there
is no compile: the programs are taken from a build of the same commit that the caller has already tested, so
the release ships the programs that passed rather than a rebuild of them. Without it the build compiles through
the shared compiler cache (see [spira-config](../spira-config/README.md)): a missing `sccache` is an error
unless `SPIRA_BUILD_CACHE=off`, the target directory is passed as `--target-dir` and never as a `CARGO_*`
variable, and a caller's `CARGO_INCREMENTAL` is removed. The shadowing rule covers an executable directly in
`bin/` or `spira/` whose name is also a command in `/usr/local/bin`, `/usr/bin` or `/bin`: the release comes
first on every launcher's `PATH` and those directories end it, so such a file would silently replace a system
command.

`MANIFEST` is plain text. After the header lines it has one record per path, sorted: `<path> <sha256>` for
every regular file, `bin/` included, and `<path> -> <target>` for every symlink. It does not list itself.

### Verify

`verify` reports all failures, not the first. It checks that `MANIFEST` names the sha and matches the tree
byte for byte, that nothing is writable, that every program a unit template starts exists and is executable,
that the programs keep their function names (needed for crash reports), and that `model-bin/` is complete.
Unless `--no-pre-activate` is given it also checks that every runtime-tier external program resolves on the
release's own `PATH`, and runs the release's `spira/pre-activate.sh` under the release's own environment.

The manifest check fails on a listed file that is missing or hashes differently, a symlink that points
elsewhere, and any file or symlink the manifest does not list. The function-name check reads the symbol table
of `bin/spira-lc` without running it and requires a symbol under `spira_lc::` and the symbol `sqlite3_step`.
The dependency check reads files only and starts nothing; a row with a minimum version is judged from the
program's store directory name. For a release that carries a flake, the rows provided by the pinned tool
environment are resolved in the environment that flake builds, linked in a scratch directory, so the installed
environment is not touched by a `verify`. Both the dependency check and `pre-activate.sh` run with
`SPIRA_RELEASE` and `PATH` set from the release under verification, never inherited from the caller, so the
programs judged are the release's own.

### Judging a release by its own code

For `verify` and `activate`, if `<releases>/<sha>/bin/release` differs from the running program and the
release passes its manifest check, the process replaces itself with that program. The configuration is
resolved against the target release's registry, with its config delta applied in scratch layers, so a new
key the release adds is visible before the operator's document has it.

### Activate

The command line records the release as `published` ("activation started") and then runs the steps below.

Before the `current` link moves, in this order:

1. The hotfix rule. `--hotfix <reason>` records that an unlanded commit is running. While a hotfix stands, a
   plain activation is refused unless the new release and the landed ref both contain the hotfix commit; if
   they do, the hotfix record is cleared as superseded.
2. The config delta is completed against the release's registry and prepared as a transaction. Keys the
   release adds get their registered defaults; a new key with no usable default is refused. The added keys
   are then written to `spira.toml`.
3. The manifest check: the release tree must match its `MANIFEST`.
4. Render. Every unit file already installed that the release has a template for is rendered against the
   new release and compared with the file on disk, ignoring `Documentation=` lines. A unit whose gating key
   is unset is marked for retirement and not rendered. Any render error stops here with
   `cannot render units against <sha>; nothing changed`.
5. The pinned tool environment is built from the release's flake and linked, because the units about to
   start resolve their tools through it.
6. Changed unit files are written, each atomically. A failed write restores the files already written and
   the environment link.

The switch itself is one atomic replacement of the `current` symlink. After it:

7. Units gated off are disabled, stopped and their files removed.
8. systemd is reloaded, the broker's configuration file is brought to the new release's, and the new
   release's own `unit-ensure` installs units that did not exist before.
9. Each rendered service gets a restart decision. A reason to restart is: its start lines changed, its
   program's bytes differ between the two releases, a registry key it reads changed, a script it runs or
   reads changed, or the process is still running an executable from a superseded release. A running
   long-lived service with a reason is restarted, unless its unit says `X-Spira-NoRestart=<reason>`
   (reported as `STALE` and left) or `X-Spira-RestartWhenIdle=<how>` (reported as `WHEN IDLE`). A service
   with no reason is left running. Inactive units and one-shot units are deferred: they run the new release
   at their next start.
10. Restarts happen with the store server (`lc-serve.service`) first. A restart that fails stops the
    sequence.
11. Checks, each only if the previous passed: every restarted unit reaches `active` within `--settle`
    seconds; each stays up; processes still on a superseded executable are restarted once more; the
    lifecycle store answers a `list --state READY` and a content read through the new release. Then two
    warm-up reads must answer inside `--read-limit-ms`, retried for up to `--warm-wait` seconds; a store
    that stays slow is a warning only, since another restart would make it cold again.
12. The record: the activation is pushed on `history`, the state becomes `activated` with the list of
    restarted units, a hotfix is recorded if one was declared, and the config undo record is saved.

Any failure from step 7 to step 12 undoes the switch in this order: the tool environment link, the unit
files, the broker configuration, the `current` link (to the previous release, or removed if there was
none), a systemd reload, and a restart of every unit that was restarted. The configuration document is put
back, the history and hotfix records are restored, and the release is recorded `rolled_back`. The message is
`activating <sha> failed, rolled back to <prev>`; anything the undo could not restore is listed under
`UNDO INCOMPLETE`, `CONFIG RESTORE INCOMPLETE` or `THE RECORD OF THE UNDONE ACTIVATION IS STILL THERE`.

Past the last point of undo: superseded tool environments are collected, failed units are revived, running
one-shot units get up to `--drain-wait` seconds to finish and are then restarted, units listing changed
`X-Spira-StartWhenChanged` paths are started, the channel plugin is given to the agent client, and keys the
release removes are deleted from `spira.toml` (see "Removed keys" below for which are held back).
`release/active` is published, and `prune` runs; a `prune` failure never fails the activation.

Details of those steps that an operator meets:

- **Which units.** Activation re-renders every regular file in the user unit directory that maps back to a
  template in the new release: a shared unit by its own name, and a per-instance unit
  `spira-<x>-<instance>.<service|timer>` to the template `spira-<x>.<service|timer>`. A symlink there is a mask
  the operator placed and is not touched, and a file with no template is left alone. Units are rendered
  against `<releases>/<sha>` and never against `current`, so a unit file states exactly what it runs.
- **Rendering.** Every `@KEY@` in a template is replaced. A key a template uses that has no value is a refusal
  naming the key and the template, except the few listed in `OPTIONAL_EMPTY` in `units.rs`
  (`SPIRA_PATH_TAIL`, `SPIRA_REPO_MAP`, `SPIRA_LC_PASSWORD_FILE`, `SPIRA_LC_STORE_PATH`), for which empty is an
  ordinary value.
- **A script's inputs.** For a service that runs a shell script, the inputs compared between the two releases
  are the script, every file it sources, and every path it names relative to its own directory or
  `$SPIRA_HOME`, followed through sourced files and named scripts. A sourced name that is computed resolves
  only through a `# shellcheck source=<path>` line directly above it. When a script cannot be resolved this
  way, all of `spira/` is compared and the reason names the line. The registry index and the two generated
  registry scripts are left out of every comparison, since they are derived from the registry.
- **Dwarves.** Activation never restarts a dwarf. Dwarves run in transient units with no file in the unit
  directory, and the release a dwarf started from stays on disk, so its tools keep working. An active one-shot
  unit likewise finishes its run from the old release.
- **Removed keys.** A key the release removes is deleted from the document at this activation unless the
  release being replaced still declares it, in which case it is held, because that release's running
  processes would refuse a document without it. A release that stops registering a scheduler task lists it
  under `removed_tasks`, and activation drops that entry from `spira.task_modes`; an entry there that names a
  task the release neither registers nor lists is a refusal that names the entry. A `renamed` entry carries
  the operator's value to the new key.
- **The channel plugin** is installed by running the new release's `spira-install --channel-plugin`, and only
  when `spira/claude-plugins` differs in bytes from the release that was current before, or cannot be
  compared. A failure is a `release: WARN:` line and does not undo the activation. A rollback does not run the
  step, so after rolling back across a plugin change it is run by hand.
- **Window indexes.** On an activation, not a rollback, the new release's `spira-lc admin-ensure-indexes` runs
  under a time bound and its answer is printed. It is skipped, with a line saying why, when `spira-lc` runs as
  a system service or `SPIRA_INSTALL_LC_STORE_CONSIDERED` is set. A failure is a warning.

### Rollback, status and prune

`rollback` needs at least two entries in `history` and requires `current` to equal the top one. It prepares
the saved undo record of the top activation as a config transaction against the previous release, then runs
the same switch toward the previous release with three differences: no new units are installed, the store
read checks are skipped (the release served before), and a unit that does not come up is restarted once
more and then reported instead of undoing the switch. Afterwards the top entry is popped from `history`,
the undo record is cleared, the hotfix record is set to what the previous entry was activated with (or
cleared), `release/active` is published, and the release that was left is recorded `rolled_back`.

What a rollback restores: the `current` link, every installed unit file as the previous release renders it,
the tool environment, the broker configuration and the configuration keys the undone activation added or
changed. What it does not do: remove unit files that only the newer release installed.

`status` prints `current`, `previous`, a `RUNNING UNLANDED <sha>: <reason>` line while a hotfix stands, and
an `ALERT` line once the hotfix is older than the threshold. Other programs read those two lines from `status`
and do not work out the age or the threshold themselves. `status --json` prints `current` and every recorded
release, newest first, with its state, reason, age and events. A release that was built before it had a state
record is given one on its next move, with the earlier states filled in and each such event saying so.

A `--hotfix` given while another hotfix stands replaces it; the reason must not be empty. The standing hotfix
is superseded only when its commit is an ancestor of both the new release's commit and the landed ref.

`prune` keeps the newest `keep` releases by build time, plus `current`, the rollback target, a standing
hotfix, and any release a git hook or a live process still refers to.

### Tarballs and hooks

`install-tarball` is the path for a machine with no checkout. It unpacks a tarball named `spira-<timestamp>`
beside the other releases, swaps `current`, restarts active harness services and prunes. On a fresh machine
it first produces `spira.toml` from `--answers` or by asking.

The tarball must be named `spira-<timestamp>.tar.gz` or `.tgz`, and the release directory takes that name
without the extension; any other name is refused (exit 1) before anything is touched. A release of that name
that already exists is not unpacked again, so running the verb on an installed tarball is a cheap
re-activation. A new one is extracted into a staging directory, checked to have produced the promised
directory, moved into place and only then marked read-only, because moving a directory to another parent
needs write permission on the directory itself. This path is looser than `activate` on purpose: it renders no
units, so it restarts every active `spira-*.service` that is not transient instead of only those that changed;
a failed reload or restart is a `release: WARN:` line and not a rollback, since the caller wraps the whole
deploy in its own; and it makes no manifest check, because a tarball's manifest hashes only the shipped
programs. Pruning here orders releases by name, which is the timestamp.

`session-hook` registers exactly one hook and one status line however many times it runs. The registered
command is addressed through `<releases>/current`, never a sha directory, and carries its own environment
(`env SPIRA_RELEASE=... PATH=... <command>`), because the agent client runs it under the client's environment
and not a launcher's. An entry is recognised as the harness's by the suffix of its command, not by an exact
match, so `install` converges any number of earlier forms to one entry and `status` reports an old form as
`STALE`. `install` refuses, changing nothing, when the hook script or the meter program is not an executable
file. `install` and `status` need the releases directory to build the command; where there is no `current`
link they address `SPIRA_RELEASE` directly. `uninstall` and `prune` touch only the settings file and need no
configuration, so they work on a machine whose releases directory cannot be found. The settings file is
rewritten atomically with its other keys in their original order, and the prior content is kept as
`<path>.spira.bak` when it differs.

`intake` has no default: with `SPIRA_ALERT_GLOB` unset every subcommand prints why it does nothing and exits
0. For each alert template the glob matches it writes the drop-in `50-spira-intake.conf`, a second
`ExecStart=-<incident script> systemd %i`; the leading `-` keeps a failure of the incident script from failing
the alert, and a drop-in survives the template being re-rendered. Only drop-ins that would change are written,
systemd is reloaded only when one was, and the result is verified by reading the merged unit of the
template's `@probe` instance.

`session-hook` edits the agent client's settings file so each session starts with the harness's hook and
status line, addressed through `current` so they follow activations. `intake` writes `OnFailure=` drop-ins
for units matching the alert glob.

### Acceptance

`acceptance <tag>` proves a published release on a scratch machine. It starts with prerequisites (required
programs on `PATH`, a user systemd manager, the scratch repository is a git repository) and stops if one is
missing. Each phase begins with a positive control, a check that must fail on purpose, so a check that
cannot fail is caught. Every check prints `ok` or `FAIL` with a name starting `phase <letter>:`.

| Phase | What it does | Needs |
|---|---|---|
| A, fresh install | Obtains the tag's tarball (`--tarball`, or waits for the forge asset and downloads it), writes operator answers, runs `release install-tarball`, checks the required programs and `model-bin/`, checks the scratch setup has a repository in each landing mode and that readiness passes. Then files a probe bead, sees a builder can claim it, watches it move through its lifecycle states in order, checks no log records a missing program, checks the cadence tool, and uninstalls, leaving no harness units. | The tag. |
| B, upgrade | Installs the predecessor, snapshots the unit set, deploys the tag, and checks: no rollback happened, one-shot units ran, the tag sidecar names the tag, and the production path points into the releases directory. | `--prev-tag` |
| C, rollback | Deploys the predecessor again and checks the unit set equals the snapshot, then uninstalls. | `--prev-tag` |
| D, aged install | Installs an older release (`--aged-tag`, else the predecessor), writes real state (an open bead, a closed bead, two memories), confirms the loop is live, upgrades to the tag, and checks the old beads have lifecycle rows, no unit is failed, and a new bead lands. | `--prev-tag` |

The verdict line is `PASS` when nothing failed and the upgrade phases ran or were waived, `PARTIAL` when
nothing failed but they were skipped without a waiver, and `FAIL` otherwise. `--waive-upgrade` records a
waiver for one cut; a cut whose predecessor was waived must run the upgrade phases unless a waiver is
declared for its own commit or a standing waiver is in force. With `--record`, the verdict is written as a
git note on the tag in the notes repository. Logs and state are kept in a forensics directory that the last
line names.

Each check also appends one JSON line to `<forensics>/checks.jsonl` with its phase, name, verdict, reason and
timing. The first failure in a phase takes a snapshot into `<forensics>/NN-first-fail-<phase>/` (timers, unit
status, journals, store reads, the run directory, process and disk state), and the end of the run takes
another; a failure to take a snapshot never changes the verdict. A check that cannot look at what it checks
reports `FAIL`: a count that cannot be read is a failure, not zero. Every store read goes through the
installed release's own `spira-lc` under that release's launcher environment. The exit code is 0 when every
check passed, 1 when one failed, and 2 for a usage error or a failed prerequisite; `--record` without
`--notes-repo` or `SPIRA_NOTES_REPO` is a usage error. `SPIRA_ACCEPT_CALL_SECS` (default 180) bounds each
call, `SPIRA_ACCEPT_ASSET_WAIT_SECS` (default 600) bounds the wait for the forge asset, and
`SPIRA_ACCEPTANCE_FORENSICS` names the forensics directory.

### `round-recert` and `vm-repro`

`round-recert --batch <id> --repo <repo>` drives one open round to its end outside the scheduler. It first
reads `queue round status <repo>` and refuses a batch that is not listed or whose phase is `landed`,
`settled`, `abandoned` or `discarded`. If a unit named `round-recert-<batch>` is already running it reports
that and exits 0. Otherwise it starts itself with `--drive` in a transient user unit of that name through
`systemd-run`, and returns; the pass then outlives the caller.

The driven pass runs `queue round certify <batch> <repo> --by operator` (deadline 7200 seconds). An exit
code of 77 means the round VM produced no output; certify is tried once more, and a second 77 parks the
round, left open. Any other non-zero result prints what certify named as red and stops. On green it runs
`queue round land` (deadline 3600 seconds) and then re-reads the status: the round gone with exit 0 is
"landed"; gone with exit 3 is "landed but its release was not activated"; anything else is `LAND FAILED`.
Every `queue` call is retried up to 20 times, 15 seconds apart, while its output shows contention (a held
queue lock, or the lifecycle store unreachable).

`vm-repro <bead-id>` reruns one round member's build-then-test sequence on the host, for a member that is red
only in the round's VM. It adds a detached worktree of the bead's branch tip at `<run>/worktree/vm-repro-<bead>`,
builds the workspace in release profile there, and runs the tree's own `testenv` over the chosen suites. With
no `--suites` it takes the suites the bead's newest round recorded red. It prints the verdict line, the lanes
and suites that ran, and one outcome: `REPRODUCED`, `NOT REPRODUCED` (the selection passed, or failed
differently from `--was`) or `NOTHING TESTED` (every suite was skipped). `build.log` and `testenv.log` are kept
in `<run>/vm-repro/<bead>/`, and the worktree is removed on every exit. The exit code is 0 for green, 1 for
red, 3 for a fault (a failed build is one) and 2 for usage.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| No run directory | `no run directory: pass --run, or set spira.run` | Set the key or pass the flag. |
| Tree tracks a reserved name | A refusal naming the file | Remove it from the tree. |
| Declared program not built | A refusal naming the program | Fix the build. |
| `MANIFEST` mismatch or writable path | One line per problem from `verify` | Rebuild; a release is never repaired in place. |
| No `spira/pre-activate.sh` | `refusing an unverifiable release` | Build from a tree that has it. |
| Pre-activation script fails | The last ten lines of its stderr | Fix the cause and rebuild. |
| Hotfix standing | `refusing to activate <sha> over RUNNING UNLANDED ...` | Land the fix, or `release rollback`. |
| New key has no default | A refusal naming the key | Set it with `spira-config set --release <dir>`. |
| Units cannot render | `cannot render units against <sha>; nothing changed` | Fix the template or the missing value. |
| A unit does not come up, or the store does not answer | `activating <sha> failed, rolled back to <prev>` | Read the unit's journal. |
| `history` and `current` disagree | `the record and the system disagree, refusing to guess` | Inspect by hand, then activate a known sha. |
| Units down after a rollback | Each named with `systemctl --user start <unit>` | Start them. |
| Illegal state move | `release <sha> is <from>; it cannot become <to>` | Follow the order: build, verify, activate. |
| Undo could not finish | `UNDO INCOMPLETE:` followed by each step that failed | Do the named steps by hand; `current` and the unit files may disagree. |
| Dropped keys could not be removed after a good switch | `<sha> is active but the config keys it drops could not be removed` | Remove them with `spira-config unset`. |
| `round-recert` on a round that is not open | `round-recert: refused: round <id> is not open in <repo> (...)` | Name an open batch. |
| Round VM silent twice | `round-recert: <id> is parked: VM produced no output on two fresh VMs running` | Investigate the VM; the round stays open. |

## How it is tested

Unit tests in `src/tests.rs` and `src/acceptance/tests.rs` drive build, verify, activate, rollback, prune and
the acceptance phases against fakes: `FakeGit`, `FakeCargo`, `FakeSystemctl` and a fake `Host` with a fake
clock. They touch no real systemd and run no real compiler.

Five integration tests behind the `integration` feature cover the acceptance host, the pre-activation store
check, activation against a real registry, the handover to a release's own program, and git error reporting.

The real end-to-end path (install from a tarball, land a bead, upgrade, roll back) runs only in the
acceptance workflows. The nix build of the tool environment is faked everywhere in this crate.
