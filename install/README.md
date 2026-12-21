# install

`install` puts a harness on a machine and keeps its systemd units matching the release in force. A harness is
a set of user-level systemd services and timers, a database, a run directory and a few hooks; getting from an
unpacked release to a running one takes many ordered steps, and each can fail in ways that must leave the
machine usable. The crate provides the installer program, a unit renderer and two narrower unit tools. It is
called by an operator, by the deploy and uninstall scripts under `spira/`, and by `release activate`; it
calls `spira-config` for values, `doctor` for the preflight, `release` for hooks and `systemctl` for units.

## Interface

### Programs

| Program | Purpose |
|---|---|
| `spira-install` | The whole installation, phase by phase. |
| `units-install` | Render and install the unit files only; also lists what the manifest holds. |
| `unit-ensure` | Bring unit files up to date without restarting anything that is running. |

`spira-install [<instance>]` takes these flags:

| Flag | Effect |
|---|---|
| `--dry-run`, `--dry` | Print what would happen. |
| `--ephemeral` | A throwaway instance (named `eph-<pid>` when none is given): no session hook, no channel plugin, no alert intake. |
| `--no-session-hook` | Skip the agent client's session hook. |
| `--system-user` | Run as root: create only the lifecycle store's system user and system unit. |
| `--proc-starts` | Run as root: install and start only `spira-proc-starts.service`. |
| `--system-io` | Run as root: turn IO accounting on for the system manager (`/etc/systemd/system.conf.d/spira-io-accounting.conf`, then `daemon-reexec`). |
| `--channel-plugin` | Install only the agent client's `spira-sub` channel plugin. |

Exit codes of `spira-install`:

| Code | Meaning |
|---|---|
| 0 | Installed and ready. |
| 1 | Preflight, dependencies or a guard refused. Nothing was changed by later phases. |
| 2 | A phase failed, or a flag was wrong. |
| 3 | Installed, but the readiness check did not pass. |
| 5 | A conflict with another installation. `SPIRA_INSTALL_CONFLICT_CONSIDERED=1` overrides. |

`units-install [<instance>]` accepts `--diff` (print differences, change nothing), `--render` (render to
stdout), `--drift` (print the unit drift check's lines or `units: clean`, change nothing; exit 0
clean, 1 drift, 3 unreadable), and listing flags `--list-manifest`, `--list-enable`, `--list-optional`,
`--list-templates`, `--list-union`, `--list-manifest-union`. Any other flag is refused with the usage line,
exit 2, before anything is installed.

`unit-ensure [--diff] [--retire]` writes missing or changed unit files and reloads systemd. `--retire` also
stops, disables and deletes units the release no longer ships.

### Library

Other crates use `manifest::build` (which units an instance has), `values::render` (fill a template),
`decide::decide` (what to do with one unit), `bootstrap::{unit_dir, templates_dir, host_from_env}`, and the
drift checks `unit_drift`, `checkout_drift` and `bdi_drift`.

### Environment and keys

`spira-install` requires `SPIRA_TOML` and `SPIRA_RELEASE`, and takes its home from the release: every location comes from one of those two, and an inherited `SPIRA_HOME`, `SPIRA_REPO` or path key does not stand in for the config. It reads, among others, `SPIRA_RUN`, `SPIRA_DB`,
`SPIRA_DOLT_DATA`, `SPIRA_RELEASES`, `SPIRA_PROD`, `SPIRA_INSTANCE`, `SPIRA_SCCACHE_DAV_ADDR`,
`SPIRA_ALERT_GLOB`, `SPIRA_DESIRED_FRAGMENTS_DIR` and `SPIRA_MAIL_READERS` through `spira-config`.
`SPIRA_INSTALL_FORCE` skips the unit preflight, `SPIRA_SYSTEMCTL` names a substitute `systemctl`, and
`SPIRA_DOCTOR_INSTALLING=1` is set for the preflight so `doctor` tolerates what the installer is about to
create.

With `spira.home_repo_ships_release` `false`, a unit preflight run from a release measures no release currency (it neither refuses a release behind the landing ref nor one whose commit the repository does not know) and prints one line saying so.

## State it owns

- Unit files in the user's systemd directory (`$XDG_CONFIG_HOME/systemd/user`, else
  `~/.config/systemd/user`), rendered from the templates under `<release>/systemd/`.
- Two ledgers in that directory: `.spira-installed-units` (every unit this crate installed, one name per
  line, used to retire units a later release drops) and `.spira-deferred-enable` (units whose enabling was
  postponed because their program did not exist yet).
- The lifecycle store's same-user credential files, mode 0600, created in phase 1.5.
- The first `spira.toml`, when none exists (written through `spira_config::init`).
- The beads database, created in phase 3 through `spira-lc admin-create-beads`.

## How it works

### Phases

`spira-install` first prepends `<release>/bin` and `<release>/spira` to `PATH`, then runs these phases in
order. A failed phase stops the run.

| Phase | What happens |
|---|---|
| -2 config | First, so a launch with no config writes it before anything reads it: ensures `spira.toml` exists and validates, then resolves the database, run, data and releases directories. With `--dry-run` and no config, stops here. |
| -1 dependencies | Fetches the few external programs the harness pins into `~/.local/bin`, turns off the database's own telemetry, and builds the pinned tool environment from the release's `flake.nix`. |
| 0 preflight | Runs `doctor`. A non-zero exit ends the install with code 1. |
| 0.5 conflicts | Refuses when another installation would collide: a scheduler unit exec'ing outside the `bin/` rendered from `spira.prod`, a live dwarf under `spira.prod`, a held gate lock on the home repository (or no checkout registered for it), another instance using this run directory, or a database server on the port serving another data directory. |
| 1.5 credential | Creates the lifecycle store's credential and its read-only twin. |
| 3 database | Refuses a database inside a git checkout or one that has a remote; starts a temporary database server, waits for it, and creates the beads database, retrying up to three times. |
| 4 units | Refuses unless `home_repo` has a registered git checkout, which the units take as `--repo`. Ensures the operator's mailbox, runs the unit preflight, renders and installs units, then waits for the database service and the store to answer. |
| 4.4–4.5 | Starts the content reader and the control store. Seeds the statutes once the content store answers, sweeps stale certify locks, and enables lingering so user units run without a login. |
| 4.7 desired state | Composes the release's `desired-state/examples/default.toml` with any fragments; a release without it fails the phase. |
| 4.8 round records | Removes leftover per-repository round record files, refusing while one names a round the store still holds open. |
| 4.9 funnel mapping | With `spira.tailscale` true and the `forge.changed` listener configured, maps Tailscale Funnel's `/github` on `spira.forge_hook_funnel_port` to the listener's loopback port. Refuses a port that already serves another handler, since Funnel is per port; warns and continues while tailscale is down. With `spira.tailscale` false it runs no `tailscale` and says it skipped the phase. |
| 5 hooks | Installs the bead-exclusion hook in the checkout registered for `home_repo`, the session hook, the channel plugin (without `claude` on `PATH`, a warning naming the later command instead), and alert intake when a glob is configured. |
| 6 cockpit | Brings the cockpit layout up. |
| 7 verify | Runs the readiness script and restarts the loom. Not ready gives exit 3. |

### The unit manifest

`manifest::build` decides which templates an instance gets from a few facts: the instance name, whether a
database data directory and a durable copy are configured, whether a compilation cache address is set, and
whether the lifecycle store runs as a system service. Each entry says whether the unit is enabled at
install. Services always present include the scheduler (`spira-runtime.service`), the message broker, the
lifecycle store server, the loom, the metrics stack and the subscriber service for the operator's agent.
The database service and its garbage-collection unit exist only when a data directory is set. Two system
units (`spira-lc.service`, `spira-proc-starts.service`) are listed as optional, since only the root-only
phases install them.

An installed unit named `spira-*.service` or `spira-*.timer` gets the instance before its extension
(`spira-runtime-prod.service`), so two instances can share a machine. Other units keep their plain names.

### Rendering

A template holds `@KEY@` placeholders. `values::render` replaces each with a value from the host: the
release, the config spec, the run directory, the database paths, the instance, and the launcher `PATH`
pieces. It also rewrites `%i` to the instance and gives a timer's `Unit=` line the instance suffix. A
placeholder nothing fills is refused, and so is a template that uses `@DOLT@` when the database program is
not on `PATH`. Output ends in exactly one newline, so rendering twice gives identical bytes and a diff means
a real change.

A key the host does supply is substituted even when its value is empty; only a placeholder with no key at all
is refused. This is more permissive than the renderer `release activate` uses, which refuses an empty value
for all but a few keys, because an install on a fresh or test machine legitimately has some values unset.
`spira-install` runs the unit phase in process; the separate `units-install` program exists for callers that
must render under another release's environment. Both resolve host values, the manifest and the unit
directory in `bootstrap`, and both run the same preflight in `checks` (path collisions between instances, the
checkout's landing ref, live dwarves), so they cannot reach different answers on one machine.

### Deciding per unit

After writing changed files and reloading systemd, `install_units::run` decides one action per unit from
six facts, first match wins:

| Condition | Action |
|---|---|
| Masked | Leave it. |
| Suspended by the harness | Leave it. |
| Disabled by the operator | Leave it. |
| The world is halted | Enable, do not start. |
| Unchanged and active | Skip. |
| Changed and active | Restart. |
| Otherwise | Enable and start. |

A running one-shot unit is allowed to finish (up to 300 seconds) before its replacement starts. The database
service refuses a manual stop, so it is killed and left to restart. Timers are held until the beads store
answers. A unit whose `ExecStart=` program is missing is recorded in the deferred ledger and enabled by a
later run. Units in the installed ledger that the manifest no longer contains are stopped, disabled and
deleted. While a unit is in the deferred ledger, its `disabled` state is not read as the operator's choice; the
first `unit-ensure` or `units-install` run that finds its program enables it.

The last act of `units-install` is an end-state check: every unit it enabled must be `active`. It waits up to
`SPIRA_INSTALL_ACTIVE_WAIT` seconds, because a unit of type `notify` can report not-active for a moment after
it is enabled and started, and then names the units still not active and fails. Metrics units that are still
pulling their container image are reported as starting, not failed. Inside a test fixture (`SPIRA_IN_TESTENV`
set) the store server and the scheduler are named in a warning and do not fail the run, since a fixture
install never builds the store they need; outside a fixture every unit that is not active is fatal.

### The beads store

Phase 3 needs `SPIRA_DOLT_DATA` and refuses by name when it is unset. On a machine with no store it runs
`spira-lc admin-create-beads` against the temporary server. A refusal from that verb is final. Any other
failure is retried, up to three runs in all, and the database is dropped between runs only when the failed
run printed the line saying it had begun creating it, so a database found holding anything is never dropped.
Both waits for a store, in phase 4 and before `units-install` arms the timers, are `spira-lc admin-store
ping`. The installer never starts the `bd` program.

`unit-ensure` is the gentle variant that `release activate` runs: it writes files and reloads, never restarts
a running service, and enables only units that are new or were deferred.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| `SPIRA_TOML` or `SPIRA_RELEASE` unset | A refusal naming the variable; exit 1 | Export both. |
| `doctor` finds a fatal problem | The doctor report; exit 1 | Fix what it names. |
| Collision with another instance | The key and the other instance's file; exit 5 | Change the value, or set the override after checking. |
| Database inside a checkout, or with a remote | A refusal naming the path; exit 2 | Move the database. |
| Template has an unfilled placeholder | `has placeholders nothing fills` | Add the key to the config or fix the template. |
| The binary's release is not the one `current` names | A stale-release refusal | Run the installer from the current release. |
| Checkout not on its landing ref | A refusal from the unit preflight | Update the checkout, or set `SPIRA_INSTALL_FORCE`. |
| Round record names an open round | A refusal naming the batch | Let the round finish or abandon it. |
| Units not active after install | A list; fatal units fail the phase, others warn | `systemctl --user status <unit>`. |
| Readiness check fails | The readiness output; exit 3 | The install is complete; fix what readiness names. |
| `--channel-plugin` with no `claude` on `PATH` | `claude is not on PATH`, then what to do; exit 2 | Install the agent client and run it again. |
| Agent client refuses the plugin | The client's message; exit 2 from `--channel-plugin` | Update or sign in to the client. |

## How it is tested

Unit tests cover the manifest, rendering, the per-unit decision, the ledgers, the guards and the phase
orchestration. They use a fake `Systemctl`, a fake dependency trait with a fake clock, and temporary
directories; no real systemd is touched. `src/cells.rs` names the use cases the tests must cover.

Four integration tests behind the `integration` feature (`tests/units_lint.rs`, `broker.rs`,
`metrics_stack.rs`, `seed.rs`) render the real templates under `systemd/` and check them.

A full install on a real machine is exercised only by `release smoke` and the acceptance workflows, not
by this crate's own tests. The root-only phases are not run by any test here.
