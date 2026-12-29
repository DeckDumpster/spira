# release

`release` builds, checks, activates and rolls back releases of the harness. A release is an immutable
directory holding one commit's programs, scripts and unit templates; the running harness is whichever
release the `current` symlink names. Running from a release rather than a checkout means a merge changes
nothing until someone activates it, and a bad activation can be undone. The landing pass, the `skew` check
and the deploy scripts call this program; it calls `git` and `cargo` to build, `systemctl` to restart units,
`spira-config` for values, and the new release's own `unit-ensure` and `spira-install --channel-plugin`.

## Supported hosts

A published tarball's binaries run on a Linux x86-64 host with **glibc 2.35** or newer. Every tarball
is built with `make release-bins`, which links against that version, and `release smoke` fails a release
that asks for more: a `bin/` program needing a newer `GLIBC_` symbol version, weak or strong, or
`round-vm driver` or `work` not running cleanly in a glibc 2.35 container.

## Interface

### Programs

`release` and `round-recert`. Every `release` verb accepts `--releases D` and `--run D`; without them the
directories come from `SPIRA_RELEASES` and `SPIRA_RUN`. Exit codes are 0 for success, 1 for failure and 2
for a usage error; `activate` and `rollback` also exit 75 when another of either is running (see "One at a
time").

| Verb | What it does |
|---|---|
| `build <commit> [--repo R] [--target-dir T \| --bin-dir D]` | Builds `<releases>/<sha>` and prints the sha. |
| `verify <sha> [--no-pre-activate]` | Checks a built release and reports every failure. |
| `activate <sha> [--hotfix <reason>] [--landed-ref REF] [--settle S] [--drain-wait S] [--read-limit-ms MS] [--warm-wait S]` | Makes the release current and restarts what changed. |
| `rollback [--require-ready] [--settle S] [--drain-wait S]` | Returns to the previous activation; with `--require-ready`, only onto a target that comes up and is ready. Exit 0 when the target stands, 1 when it does not (see Rollback). |
| `status [--json]` | Prints the current and previous release and any standing hotfix. |
| `activating` | Prints `none`, or as JSON the sha of the activation or rollback running now and the units it waits on (none yet, early or late in the run). A crashed or killed activation answers `none`; an activation whose record cannot be read is an error. |
| `prune [--keep N]` | Deletes old releases. |
| `import <tarball>` | Makes `<releases>/<sha>` from a published tarball and prints the sha; `current` does not move (see "Tarballs and hooks"). |
| `install-tarball <tarball> [--answers F] [--dry-run] [--skip-restart]` | Unpacks a published tarball as a release and makes it current. |
| `config-stage <tree>` | Prints a `SPIRA_TOML` spec in which a source tree's config delta is applied in scratch layers. |
| `session-hook install\|status\|uninstall\|prune <substring>` | Manages the agent client's session-start hook and removes the harness's retired status line. |
| `intake install\|status\|uninstall` | Wires failing units to the incident script. |
| `smoke --tarball <path> [--agent <path>] [--executor <path>]` | Installs a tarball on a clean machine, checks it against the oldest supported glibc (see "Supported hosts"), lands one item with a stub agent, and prints PASS or FAIL. With `--executor`, it then registers that built executor for the builder persona and lands a second item through it, failing as `executor <step>` when that item does not land or the executor holds no ended session. The install starts the metrics units, so the machine needs `podman` in a directory the installed release searches (not merely on the caller's `PATH`) and access to the pinned images. |
| `smoke-local <tree>` | Builds a tree's tarball and release files; in a container, builds the current and previous release's executors from those files and runs `smoke --executor`; records the `smoke` local pass. The executor's `PATH` holds `saga-adapter`, the system directories and nothing else of the release. A green here does not cover the acceptance machine's own tool layout, which `.github/workflows/acceptance.yml` supplies. |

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
- `<run>/release/activating`: the running activation's `{sha, units}`, under an exclusive `flock` the activation holds while it waits on the units it restarted. The lock goes with the process, so a dead activation leaves nothing to read. The reconciler asks `activating` and leaves those units to the activation.
- `<run>/release/activation-spans`: `start <epoch>` when an activation or rollback begins that wait, `end <epoch>` when it is over; the newest 100 lines are kept. The watchtower reads them so a restart's own effects are not raised as a fault.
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

A release named by version, not by commit (from `install-tarball`), carries the tarball's MANIFEST. `verify`
checks only that each program it lists is present and unchanged, says so, and records nothing.

### Judging a release by its own code

For `verify` and `activate`, if `<releases>/<sha>/bin/release` differs from the running program and the
release passes its manifest check, the process replaces itself with that program. The configuration is
resolved against the target release's registry, with its config delta applied in scratch layers, so a new
key the release adds is visible before the operator's document has it.

### One at a time

`activate` and `rollback` hold an exclusive `flock` on `<run>/release/activation-run` from before their first
record to their last, an undo included. A second one does not wait: it changes nothing, names the release
being activated and exits 75; run `release activating`, and run it again when that prints `none`. The lock
goes with the process. `release` never takes `<queue dir>/<repo>/lock.activate`: its callers hold that one
while they run `release activate`.

### Activate

Before anything changes, the release's record is made able to become `activated`: `accepted` and
`rolled_back` move to `published` ("activation started"), as does any release `current` does not name; a `cut`
release is refused, naming `release verify <sha>`. Then the steps below run.

Before the `current` link moves, in this order:

1. The hotfix rule. `--hotfix <reason>` records that an unlanded commit is running. While a hotfix stands, a
   plain activation is refused unless the new release and the landed ref both contain the hotfix commit; if
   they do, the hotfix record is cleared as superseded.
2. The config delta is completed against the release's registry and prepared as a transaction. Keys the
   release adds get their registered defaults; a new key with no usable default is refused. Keys nobody set
   move to the release's defaults (see "Shipped defaults"). The added and moved keys are then written to
   `spira.toml`.
3. The manifest check: the release tree must match its `MANIFEST`.
4. Render. Every unit file already installed that the release has a template for is rendered against the
   new release and compared with the file on disk, ignoring `Documentation=` lines. A unit whose gating key
   is unset is marked for retirement and not rendered. Any render error stops here with
   `cannot render units against <sha>; nothing changed`.
5. The pinned tool environment is built from the release's flake and linked, because the units about to
   start resolve their tools through it.
6. Changed unit files are written, each atomically. A failed write restores the files already written and
   the environment link.

When the new release's `spira/saga-version` differs from the running release's, the world is then drained
(`world drain --owner release-activate`), because the dwarf that judges a session must read the version its
adapter wrote. Sessions that do not finish refuse the switch:
`running sessions have not finished, and the saga version changes`. A drain this started is resumed after the
switch. `rollback` does the same.

The switch itself is one atomic replacement of the `current` symlink. After it:

7. Units gated off are disabled, stopped and their files removed.
8. systemd is reloaded, the broker's configuration file is brought to the new release's, and the new
   release's own `unit-ensure` installs units that did not exist before.
9. Every rendered service that is up and not a one-shot is restarted, whether or not anything about it
   changed. Inactive units, one-shots and timers are not restarted: they run the new release at their next
   start, and a running one-shot finishes its pass undisturbed.
10. Restarts happen with the store server (`lc-serve.service`) first, then each unit after every restarted
    unit its `After=`, `Requires=` and `Wants=` lines name. A restart that fails stops the sequence.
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
`release/active` is published, the release's `incident clear-retired` clears the held alarms on its retired
list (a failure is warned of), and `prune` runs; a `prune` failure never fails the activation.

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
  processes would refuse a document without it. Activation reads the release's `task.toml` declarations and
  drops from `spira.task_mode_overrides` each entry naming a task the release does not declare, printing a line that names it. A `renamed` entry carries
  the operator's value to the new key.
- **The channel plugin** is installed by running the new release's `spira-install --channel-plugin`, and only
  when `spira/claude-plugins` differs in bytes from the release that was current before, or cannot be
  compared. A failure is a `release: WARN:` line and does not undo the activation. A rollback does not run the
  step, so after rolling back across a plugin change it is run by hand.
- **Window indexes.** On an activation, not a rollback, the new release's `spira-lc admin-ensure-indexes` runs
  under a time bound and its answer is printed. It is skipped, with a line saying why, when `spira-lc` runs as
  a system service or `SPIRA_INSTALL_LC_STORE_CONSIDERED` is set. A failure is a warning.

### Shipped defaults

A release's shipped default for a key is the literal default in its registry; a key whose default is
computed on the box or by procedure has none and is never moved. For each key with one that `spira.toml`
holds at another value, the writer record (`spira-config writer`) decides:

| Writer record | Value | Result |
|---|---|---|
| `operator` or `install` | any | kept |
| `program` | any | the new default |
| none | the replaced release's default | the new default |
| none | any other | kept |

A kept key whose default differs between the replaced release and the new one gets one `release:` line
naming the key, the kept value, the new default and the record. A key whose record cannot be read, or whose
value is of another type than the default, is kept and named with the reason. None of this refuses.

`activate` does this with the rest of its config changes, so `rollback` puts a moved value back.
`install-tarball` does it over the release `current` named before the swap, writing no undo record:
installing the earlier tarball again moves unrecorded and `program` keys to that release's defaults. It
adds, drops and renames no key. `config-stage` shows the values an activation would write. Activating or
installing the release already current changes no default and moves nothing.

### Deployment adapter

`SPIRA_DEPLOY_ADAPTER` (`spira.deploy_adapter`) names an executable by absolute path; empty, the default,
selects the built-in unit templates. A value that is not the absolute path of an executable file is refused
by the key's name, and activation never falls back to the built-in renderer. While it is set, `unit-ensure`
writes, enables and removes nothing and says so, `units-install` refuses and names `release activate <sha>`,
and `spira-install`'s unit phase installs no unit.

`release activate <sha>` and `release rollback` run `<adapter> render` under a deadline (60 s) and ask it
for the files the release needs on this host. `render` must change nothing. One JSON object arrives on its
stdin:

```json
{"sha": "<sha>", "release": "<releases>/<sha>", "instance": "prod", "unit_dir": "<dir>", "config": "<spec>"}
```

`config` is the `SPIRA_TOML` value (one path, or `base:override` layers) that reads as the config will once
the release is active. The adapter exits 0 and answers on stdout:

```json
{"files": [
  {"path": "<abs>", "kind": "unit", "content": "<text>", "mode": "0644", "enabled": true},
  {"path": "<abs>", "kind": "environment", "content": "<text>", "mode": "0600"},
  {"path": "<unit_dir>/<unit>.d/<fragment>.conf", "kind": "drop-in", "content": "<text>", "mode": "0644"}
]}
```

`mode` is an octal string. `enabled` is required on a unit. The plan is judged before the config, the tool
environment, any unit file or `current` changes, and the refusal lists every problem and says nothing changed.
A problem is: the adapter failing, overrunning or not answering a plan; no unit in the plan; a path named
twice; a unit not directly in the unit directory, with an invalid unit name or content that is not a unit
file; an environment file in the unit, releases or run directory, or a file of the operator's config; a
target that is a symlink, not a regular file, or in a directory that cannot be written; an installed unit
the built-in renderer would manage here that the plan omits.

A `drop-in` owns one systemd drop-in at exactly `<unit_dir>/<unit>.d/<fragment>.conf`; `enabled` is not read.
It is a problem when the path is at any other depth or outside the unit directory; the directory is not
`<valid unit name>.d`; the fragment is empty before `.conf`, starts with a dot, does not end in `.conf` or
has a character a unit name does not; `<unit>.d` is a symlink or not a directory; the fragment is a symlink
or not a regular file; the content is not a unit file; or the path has another owner: the local-units
manifest (`SPIRA_LOCAL_UNITS`) declares it exactly in a `[[unit]]` table (remove the declaration or the plan
entry; a manifest that exists and cannot be read refuses any plan with a drop-in), the fragment is
`50-spira-intake.conf` or `cadence.conf`, another entry names the same file, or `<unit>` is not a `unit`
entry of the same plan. A `<unit>.d` that does not exist yet is made by the activation, and an undeclared
fragment already at the path is taken over and put back by an undo.

While the key names an adapter, the record an activation keeps of its plan (`deployed`, below) is the one answer to "which units should this host have":
`units-install --drift`, `--diff`, `--list-enable`, `--list-manifest` and `--list-manifest-union`, the
uninstall list and the landing pass's test of whether an activation restarts its own unit read it, and none
runs the adapter. Drift is a planned file that is missing or was changed (content or mode) since the
activation placed it, and a unit nobody planned. A recorded drop-in is clean while its digest and mode match and is never `UNSHIPPED`; missing it is
`MISSING <path> (planned drop-in, not on the host)`, edited it is `DIFFERS <path> (planned drop-in, changed
since the activation placed it)`. `--list-manifest` also prints `environment <path>` for each planned
environment file and `drop-in <path>` for each planned drop-in, which uninstall removes (that exact file, never
its directory or another fragment, followed by a `daemon-reload`). A host that names an adapter and has no readable record
answers that it cannot tell, and the listings fail naming the record; the built-in manifest never stands in.

An accepted plan is switched in the same transaction as the config and the tool environment: its files are
written (an environment file is created with its mode, never wider), `current` moves, and `unit-ensure` is
not run. Plan services that are up and not one-shots are restarted in the usual order; each new unit the plan
marks enabled is enabled and started. A drop-in that is new or changed in content or mode counts its parent
as changed (restarted when up and not a one-shot, else deferred); a drop-in is never enabled, started or told to
the readiness probe as a unit. Files the last activation's plan placed and this plan omits are removed,
their units first stopped and disabled; an omitted drop-in is only its file, removed (already gone is nothing to remove). The activation records, in `<run>/release/deployed`, each file it placed with its kind, mode, a sha-256
digest of its content and, for a unit, whether it is enabled; never the content. A failure's undo and a
rollback leave the record describing the files then in place. A failure after the first write puts every planned path back to its
earlier content and mode, or absent; units that were removed return with their earlier enabled and running
state and units that were added are stopped and removed. What could not be restored is listed under
`UNDO INCOMPLETE`. Environment content appears in no output, error or record.

`rollback` asks the adapter to render the previous release and judges that plan the same way. With the key
emptied, the next activation or rollback removes the recorded files the built-in renderer does not manage,
and its undo puts them back.

#### Readiness

With an adapter named, `<adapter> ready` judges a release once the built-in checks pass. It gets one JSON
object on stdin:

```json
{"sha": "<sha>", "release": "<releases>/<sha>", "instance": "prod", "units": ["web.service"]}
```

`units` are the units of the plan. Exit 0 is ready; any other exit is not ready and its reason is the last
line it wrote to stderr. The probe does its own waiting: it is started once per judgement and never run
again on a clock. `SPIRA_DEPLOY_READY_SECS` (`spira.deploy_ready_secs`, default 120, above zero) is its
deadline; a probe that overruns is stopped with everything it started and is not ready, as is one that
cannot be run. An unreadable deadline refuses the activation before anything changes.

The probe runs before the activation is recorded or announced, while `release activating` still names it.
Not ready undoes the activation as any failed check does. After an undo that restarted units, the restored
release's units are checked up and the probe is asked about it. The error of `release activate` then states
why the new release failed and whether the restored one is ready, or that there was no previous release; a
restored release that is not ready is reported and nothing further is switched. A plain
`release rollback` asks the probe about its target after the switch; not ready is a non-zero exit and the
target stays current. `release rollback --require-ready` judges its target as an activation does: a unit
that does not come up, or a not-ready answer, undoes the switch and the config changes, checks the starting
release's units and asks the probe about it, and exits non-zero. Its error names the target, the reason
verbatim, `previous release <sha> restored and ready` or `... restored and NOT READY: <why>`, and says that
plain `release rollback` selects the target even when it is not ready. With no adapter named there is no
probe: the target is ready when its units come up.

The record keeps both outcomes as fields of the event, which `release status --json` prints:

| event | field | value |
| --- | --- | --- |
| `activated`, `rolled_back` | `ready` | `{"ready": true}` or `{"ready": false, "reason": "..."}`; absent when the probe was not asked of this release |
| `rolled_back` | `previous` | `{"sha": "<sha>", "ready": true}`, the same with `"ready": false` and a `reason`, or `{"sha": null}` when there was no previous release; absent when the undo restarted nothing |

Records written before these fields load without them.

### Rollback, status and prune

`rollback` needs at least two entries in `history` and requires `current` to equal the top one. It prepares
the saved undo record of the top activation as a config transaction against the previous release, then runs
the same switch toward the previous release with three differences: no new units are installed, the store
read checks are skipped (the release served before), and a unit that does not come up is restarted once
more and then reported instead of undoing the switch; `--require-ready` removes that difference (a unit that
does not come up undoes the switch, as in an activation). Afterwards the top entry is popped from `history`,
the undo record is cleared, the hotfix record is set to what the previous entry was activated with (or
cleared), `release/active` is published, the restored release clears its retired alarms, and the release that was left is recorded `rolled_back`.

With `--require-ready`, a target that is not ready leaves `history`, the top activation's undo record, the
retired-keys record and the hotfix record as they were, publishes nothing and does not record the starting
release `rolled_back`, so a retry works once the target is ready. A plain `release rollback` is the explicit
incident-recovery path: it leaves an unready or down target current and says so (exit 1).

What a rollback restores: the `current` link, every installed unit file as the previous release renders it,
the tool environment, the broker configuration and the configuration keys the undone activation added or
changed. What it does not do: remove unit files that only the newer release installed (with an adapter, it does).

`status` prints `current`, `previous`, a `RUNNING UNLANDED <sha>: <reason>` line while a hotfix stands, and
an `ALERT` line once the hotfix is older than the threshold. Other programs read those two lines from `status`
and do not work out the age or the threshold themselves. `status --json [<sha>...]` prints `current` and a
`releases` list, newest first, each with its state, reason, age and events: the recent releases, the
current one and each `<sha>` asked for. Recent means the newest record, every record within a day of it
and the newest activated one. Older records move from `release/machine/` to `release/machine-archive/`
under the run directory on the next move, and are kept there. A release that was built before it had a state
record is given one on its next move, with the earlier states filled in and each such event saying so.

A `--hotfix` given while another hotfix stands replaces it; the reason must not be empty. The standing hotfix
is superseded only when its commit is an ancestor of both the new release's commit and the landed ref.

`prune` keeps the newest `keep` releases by build time, plus `current`, the rollback target, a standing
hotfix, and any release a git hook or a live process still refers to.

### Tarballs and hooks

`import` is how a host with a deployment adapter takes a published tarball through `verify` and `activate`
without a checkout. It makes `<releases>/<sha>` for the commit the tarball's MANIFEST names: the tree `build
--bin-dir` would make from the tarball's files and programs, with a full `MANIFEST`, the tarball's `repo` and
`release-repo` headers, read-only and recorded `cut`. It moves nothing else; an existing `<releases>/<sha>` is
left as it is. Before anything is named by the sha, every `bin/` and `model-bin/` line of the tarball's
MANIFEST is checked against the extracted file, and every program the workspace declares must have one. All
problems are reported together and nothing is left behind.

`install-tarball` is the path for a machine with no checkout and no adapter. It unpacks a tarball named `spira-<timestamp>`
beside the other releases, swaps `current`, restarts active harness services and prunes. On a fresh machine
it first produces `spira.toml` from `--answers` or by asking; over an existing release it moves the keys
nobody set to the new release's defaults (see "Shipped defaults").

The tarball must be named `spira-<timestamp>.tar.gz` or `.tgz`, and the release directory takes that name
without the extension; any other name is refused (exit 1) before anything is touched. A release of that name
that already exists is not unpacked again, so running the verb on an installed tarball is a cheap
re-activation. A new one is extracted into a staging directory, checked to have produced the promised
directory, moved into place and only then marked read-only, because moving a directory to another parent
needs write permission on the directory itself. This path is looser than `activate` on purpose: it renders no
units, so it restarts every active `spira-*.service` that is not transient instead of only those that changed;
a failed reload or restart is a `release: WARN:` line and not a rollback, since the caller wraps the whole
deploy in its own; and it makes no manifest check, because a tarball's manifest hashes only the shipped
programs. It creates the release's pin file before marking the tree read-only. Pruning here orders releases by
name, which is the timestamp, and keeps one a live process pinned.

`session-hook` registers exactly one hook however many times it runs, and removes a status line that is the harness's own retired meter, never a foreign one. The registered
command is addressed through `<releases>/current`, never a sha directory, and carries its own environment
(`env SPIRA_RELEASE=... PATH=... <command>`), because the agent client runs it under the client's environment
and not a launcher's. An entry is recognised as the harness's by the suffix of its command, not by an exact
match, so `install` converges any number of earlier forms to one entry and `status` reports an old form as
`STALE`. `install` refuses, changing nothing, when the hook script is not an executable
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

`session-hook` edits the agent client's settings file so each session starts with the harness's hook,
addressed through `current` so it follows activations. `intake` writes `OnFailure=` drop-ins
for units matching the alert glob.

### `round-recert`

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
| Adapter plan refused | `the deployment adapter's plan for <sha> is refused; nothing changed:` and each problem | Fix the adapter, or the host as the problem says. |
| Adapter key not an executable path | A refusal naming `SPIRA_DEPLOY_ADAPTER` | Set an absolute path to an executable, or empty. |
| A unit does not come up, or the store does not answer | `activating <sha> failed, rolled back to <prev>` | Read the unit's journal. |
| `history` and `current` disagree | `the record and the system disagree, refusing to guess` | Inspect by hand, then activate a known sha. |
| Units down after a rollback | Each named with `systemctl --user start <unit>` | Start them. |
| Illegal state move | `release <sha> is <from>; it cannot become <to>` | Follow the order: build, verify, activate. |
| Undo could not finish | `UNDO INCOMPLETE:` followed by each step that failed | Do the named steps by hand; `current` and the unit files may disagree. |
| Dropped keys could not be removed after a good switch | `<sha> is active but the config keys it drops could not be removed` | Remove them with `spira-config unset`. |
| `round-recert` on a round that is not open | `round-recert: refused: round <id> is not open in <repo> (...)` | Name an open batch. |
| Round VM silent twice | `round-recert: <id> is parked: VM produced no output on two fresh VMs running` | Investigate the VM; the round stays open. |

## How it is tested

Unit tests in `src/tests.rs` and `src/smoke/tests.rs` drive build, verify, activate, rollback, prune and
the smoke run against fakes: `FakeGit`, `FakeCargo`, `FakeSystemctl` and a fake `Host` with a fake
clock. They touch no real systemd and run no real compiler.

Five integration tests behind the `integration` feature cover the smoke host, the pre-activation store
check, activation against a real registry, the handover to a release's own program, and git error reporting.

The real end-to-end path (install from a tarball, land a bead) runs only in `release smoke` and the acceptance workflows. The nix build of the tool environment is faked everywhere in this crate.
