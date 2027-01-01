# doctor

`doctor` reports whether the harness on this machine is healthy right now. A harness depends on many things
outside its own code (programs on `PATH`, a database, systemd units, disk placement, an agent client), and a
fault in any of them shows up later as a confusing failure somewhere else. `doctor` checks each one and says
what is wrong in one report. The installer runs it as its preflight, the deploy and readiness scripts run it
after a change, `world start` runs its machine needs, and an operator runs it by hand. It reads through `spira-config`, runs `release status`, and
asks `systemctl`, the lifecycle store client and a few other programs for facts. It repairs nothing; its one
write is a probe event appended to the store.

## Interface

One program, `doctor`. With no argument it runs every check; `doctor --needs` runs only
[machine needs](#machine-needs), which is what `world start` asks.

| Exit code | Meaning |
|---|---|
| 0 | No fatal finding (warnings allowed). |
| 1 | At least one fatal finding. |
| 3 | Could not start: no configuration, or no harness home. |

The report is plain text on stdout. It opens with `spira doctor`, then prints a title per section and under
it lines tagged `ok`, `warn` or `FAIL`, each with optional indented detail lines that carry the advice. The
last line is a tally: `<n> fatal, <m> warnings — the harness is not healthy.` or
`0 fatal, <m> warnings — the harness is healthy.` A finding line is two spaces, a tag padded to five
characters (`FAIL `, `warn `, `ok   `), a space and the message. Section order and titles are fixed, and
callers pick the `FAIL` lines out of the report by that shape.

The install softening rests on timing: the installer runs `doctor` before it has changed anything, so a
missing store or a failed unit found then cannot be something this install broke, and a failed unit is
reported as pre-existing.

Values that change a check's behaviour:

| Value | Effect |
|---|---|
| `SPIRA_TOML` | Required. Names the configuration. |
| `SPIRA_DOCTOR_INSTALLING` (non-empty) | An install is in progress. Findings about things the installer is about to create become warnings; see the table below. |
| `SPIRA_OPERATED` (`0`) | The machine is a test fixture, not an operated one. Compilation-cache and operator-channel findings become warnings. Any other value, or unset, means operated. |

Every check is also a public function `check_*(&dyn World) -> Vec<Line>` in the library.

## State it owns

None of its own. The events check appends one event of type `__doctor_probe__` to an existing bead on each
run.

## How it works

At start, `doctor` requires `SPIRA_TOML`, finds the harness home (`SPIRA_HOME`, else `<release>/spira`),
and captures the resolved environment once by sourcing the home's `conf.sh` in a shell under the launcher
`PATH`. Checks read that captured map through the `World` trait (`ports.rs`), which also wraps every outside
question: is a program on `PATH`, is a unit active, what does a file hold. `run` calls the checks in a fixed
order and prints the sections. A check that has nothing to say returns no lines.

In the tables below, "install" means `SPIRA_DOCTOR_INSTALLING` is set and "fixture" means `SPIRA_OPERATED=0`.

### Machine needs

What a machine must have before anything is claimed. Each is tried, and a `FAIL` names the command that
fixes it. Install's preflight and `doctor` run them with every other check; `world start` runs them
alone and refuses on a `FAIL`. A running Spira is only reported on. On a fixture every `FAIL` here is a
`warn`. Nothing is changed, signed in, moved or built.

| Need | What is tried | Level and advice |
|---|---|---|
| required settings | Every registry key marked `REQUIRED`. | `FAIL` when it resolves empty: `spira-config set`. |
| GitHub sign-in | For each registered repository whose publish remote is on github.com, `SPIRA_GH` asks to open a pull request from a branch that does not exist; GitHub checks the permission first, so none is opened. | `FAIL` when not signed in or refused (401, 403, 404); `warn` when GitHub cannot be asked. |
| sandbox | A `bwrap` sandbox (Seatbelt on a Mac) is started as the user running the check. | `FAIL`, with the AppArmor setting when that restricts user namespaces. |
| landing-test image | For each `queue.local` repository whose landing ref carries `spira/testenv/Containerfile`: `round-vm image-check`. | `FAIL` when absent or not told, with the build command. |
| process-start counter | Linux only: the `ActiveState` of the system unit `spira-proc-starts.service`, which a missing unit reports as `inactive`. | `warn` when not `active` or not told, with `sudo <releases>/current/bin/spira-install --proc-starts`; no line when it runs. Never `FAIL`: the command is run after the install. |
| declared disks | `[disk]` in the config: for each root of [disk placement](#builds-and-disks), and each directory the table names by its path, a mount point or `memory` (comma-separated when the root has several directories). | `FAIL` when a root lands elsewhere or the mount point is not mounted; `warn` for roots with none declared. During install a declared root with no path yet is a `warn`. |

```toml
[disk]
"/tmp" = "memory"
cargo_home = "/srv/fast"
```

The names are the roots' own: a `SPIRA_` key without the prefix in lower case (`gate_target_root`,
`dwarf_build_base`, `lc_store_path`), `podman_graphroot`, `podman_volume_path` or
`docker_root_dir`. A key that
begins with `/` is that directory, `/tmp` for one; an undeclared directory of this kind is not warned about.

### Releases and configuration

| Section | What is read | Level and advice |
|---|---|---|
| release tools | Each program the release's workspace declares (the list `release build` copies into `bin/`), plus `gate.sh`, looked up on `PATH`. | `FAIL not on PATH: <names>`, with the `PATH` in force and a note that the launcher sets it. `FAIL` when the workspace cannot be read. |
| hotfix | Output of `release status`. | A line starting `ALERT` is `FAIL`: land the fix or `release rollback`. A `RUNNING UNLANDED` line alone is `warn`. |
| config files | Four steps, stopping at the first failure: `SPIRA_TOML` is set; every layer exists; the merged document validates; every key file under `<home>/conf.d` whose name starts `SPIRA_` or `COCKPIT_` resolves. | `FAIL` at each step; the last names every key that does not resolve. |
| runes overlays | Rune overlay files under `SPIRA_RUNES_OVERLAY`. | Always `ok`; lists each active overlay. |
| operator overrides | The overrides tool's own self-check. | One `FAIL override: <line>` per line it reports. |
| spira-env | The digest stamped beside the installed tool environment against the digest of this release's `flake.nix` and `flake.lock`; then each program in the environment's `bin/`. | All `warn`: not installed; no stamp; drifted, which is how an environment older than the release's flake shows (both digests); `bin/` that cannot be listed or is empty; a program whose name resolves from outside it; such a copy whose version line contains `dev:`. Advice: re-run install or activate a release. Runs no `nix`. Also reads nix.conf (`$NIX_CONF_DIR`, else `/etc/nix`): `warn` naming `min-free` / `max-free` when either is unset, with the lines to add; it changes nothing. |

### Store

| Check | What is read | Level and advice |
|---|---|---|
| database directory | `<SPIRA_DB>/.beads` exists. | `FAIL ... the harness refuses to guess a database`; `warn` during install. |
| store answers | A list call to the store with a 60-second bound. | `FAIL cannot read the store`, first two lines of the error, and `systemctl --user restart dolt-beads.service`. `warn` during install when a data directory is set and the database service is not yet active. |
| store mode | `dolt_mode` in `<SPIRA_DB>/.beads/metadata.json`. | `FAIL` when `embedded`: move the directory aside and re-run install. |
| data directory | `SPIRA_DOLT_DATA` exists. | `FAIL`; `warn` during install. Unset during install is itself `FAIL`. |
| server config | `<data dir>/dolt-server.yaml` exists. | `warn`. |
| database service | `dolt-beads.service` is active. | `FAIL` with the start command; `warn` during install. |
| unmanaged server | With no data directory set: a TCP connect to the host and port in `metadata.json`. | `FAIL ... no server answers on <host>:<port>`. |
| telemetry | The database program's `metrics.disabled` setting; the count of files in its events directory. | `FAIL` when not disabled; `FAIL cannot read dolt metrics.disabled` (naming the deadline missed, the program not found or not executable, or the signal, with its error output) when the read did not finish; `FAIL` when more than 100 files. Skipped when no data directory is set. |
| root account | Whether the database's root account accepts a login with no password. | `FAIL ... is passwordless`: run install. |
| events substrate | Writes a probe event against the first bead and counts it back. | `FAIL` when the write is refused, or reported success and did not come back. `warn` when there is no database or no bead yet. |

### Builds and disks

| Section | What is read | Level and advice |
|---|---|---|
| gate compile check | For each registered repository whose landing ref holds a `Cargo.toml`: the resolved gate definition. A check policy, a testenv gate and forge CI are taken as they are. | Any other gate is reported unless it contains `build-fence.sh`; so is a definition that does not resolve, or no landing ref. `FAIL` for the home repository (`SPIRA_HOME_REPO`), `warn` for any other, whose missing checkout is also a `warn`: a product repository never fails the report. |
| time series query layer | `SPIRA_DUCKDB_BIN` (default `duckdb`) on `PATH`. | `FAIL duckdb is not on PATH`. |
| compilation cache | `sccache` on `PATH`; the `WebDAV:` line of its `--help` output. | `FAIL` when absent, silent, or built without the backend, with the advice to re-run install; `warn` on a fixture. |
| compilation cache backend | Only when `SPIRA_SCCACHE_DAV_ADDR` is set: the `Cache location` line of `sccache --show-stats`. | `FAIL` unless it names `webdav`: `systemctl --user restart spira-sccache-server`; `warn` on a fixture. |
| host cargo config | `config.toml` and `config` under the cargo home and under each ancestor `.cargo` of `<run>/worktree`. | `warn <file> sets <keys>` for keys the harness states on every cargo call: delete them. |
| dwarf build directories | The configured build bases. | `FAIL SPIRA_DWARF_BUILD_BASE is not set`; `warn` for a base on a memory filesystem. |
| disk placement | For each heavy-write directory with no `[disk]` entry: the filesystem its canonical path (symlinks followed) lands on, and the mounted disks. | `FAIL` when it lands on the root filesystem and the machine mounts more than one disk, or the disks cannot be counted. `ok` when the machine has one disk. `warn` when the path is unknown or unresolvable |
| root-disk writers | Open files of live processes on the root filesystem, grouped by unit, command and directory; cargo target directories on it. | `FAIL` when the writer is a build or test; `warn` for other writers and for a target directory no live process holds; `warn` when the process table cannot be read. |
| identity pages | With two repositories registered: `SPIRA_IDENTITY_PROJECTS` under `SPIRA_WIKI`. | `FAIL` when either is not set or the directory is missing: the pre-landing screen holds every item. |
| round-vm mirror | The base path of any git daemon on `SPIRA_ROUND_VM_MIRROR_PORT` (default 9430), against `SPIRA_ROUND_VM_STATE_DIR` (default `<run>/round-vm`). | `warn` when a daemon serves a different directory: stop it. |

### Units, cockpit and the operator

| Section | What is read | Level and advice |
|---|---|---|
| systemd units: failed | User units matching `spira-*` in the failed state. | `FAIL <unit> is a failed systemd unit`, `systemctl --user status <unit>`; `warn` during install. |
| systemd units: start path | The `ExecStart` path of every installed unit, skipping transient and `spira-dwarf-*` units. | `FAIL` when a path is outside `SPIRA_RELEASES`: the unit runs unreleased code. |
| systemd units: mail server | When a `dovecot.service` exists: its ordering drop-in file. | `warn`: `sudo spira-install --system-user`. |
| the cockpit | The scheduler's last firing of the cockpit writer task, against `SPIRA_SNAP_STALE_S` (default 60 seconds). | `FAIL cockpit snapshot stale` when older or unknown; `warn` when the broker holds no snapshot on `cockpit/snapshot` or cannot be read. |
| operator channel | `inotifywait`. | `FAIL` per missing program with the advice to re-run install; `warn` on a fixture. Notes when `SPIRA_MAIL_MUTE` is on. |
| file watches | `/proc/sys/fs/inotify/max_user_instances`, and the inotify instances this user's processes hold. Linux only. | `warn` when fewer are left than a test run needs (88), with the command that raises the limit; `warn` when the limit cannot be read. Never `FAIL`. |
| concierge: singleton | Processes holding the operator session's name outside the managed session. | `FAIL a second concierge is live`, with the process ids. `warn` when the session script is not found. |
| concierge: channel admitted | The agent client's managed settings file. | `FAIL ... does not admit the spira-sub channel`, with how to admit it; `warn` during install or with no `claude` on `PATH`. |
| concierge: plugin | The client's own plugin list, when the release ships a plugin directory. | `FAIL`: `<releases>/current/bin/spira-install --channel-plugin`; `warn` during install. With no `claude` on `PATH`, `warn`: install the agent client, then run that command. |
| git hooks | `core.hooksPath` of the checkout against `<home>/hooks`. | `FAIL` when unset or different: `exclude.sh install`. |
| metrics stack | Only when `spira.metrics_data` is set: `podman` on `PATH`. Section omitted otherwise. | `FAIL` when absent, during install too: install it, or set `spira.metrics_data` empty. |
| mail submission | Key-value output of `spira-submission status`. Section omitted when the program is absent. | Not configured: `warn` when the tailnet is up or the user lacks operator rights. Configured: `FAIL` when not listening, firewalled, certificate unreadable or expired, or the password file is missing, too open or drifted; `warn` when the certificate has fewer than 21 days left. |

The config-files check calls `spira-config`'s library directly rather than going through `World`, so it
tests the same code every other program uses.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| `SPIRA_TOML` unset | `doctor: SPIRA_TOML is not set — it names the one source of config; there is no default path`; exit 3 | Export it. |
| Harness home not found | `doctor: neither SPIRA_HOME nor SPIRA_RELEASE is set`; exit 3 | Set one. |
| Harness home has no `conf.sh` | `doctor: <home> holds no conf.sh`; exit 3 | Point the variable at a harness. |
| The store client is not in the release | The tool lookup's refusal; exit 3 | Run from a complete release. |
| Any check | A `FAIL` or `warn` line whose detail names the remedy; exit 1 if any `FAIL` | As the detail says. |

A probe that cannot be answered is reported as such (`cannot tell ...`, `cannot query ...`); it is never
counted as healthy. If sourcing `conf.sh` fails, the captured environment is thin and the checks that read
it report missing values one by one.

## How it is tested

About 140 unit tests in `src/tests.rs` run each check against a fake `World` holding an environment map,
files, unit states and canned program output, one scenario per decision in a check.

There are no integration tests in this crate. The real adapter (`real.rs`) is exercised when the installer
and the acceptance run invoke the program. The config-files check runs against real files in temporary
directories, since it bypasses the fake.
