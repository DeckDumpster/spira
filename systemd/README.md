# systemd (unit templates)

This directory holds the templates from which `install` renders the harness's systemd units, plus three
configuration files that are rendered the same way. A template is not a unit: it contains `@NAME@`
placeholders (`@SPIRA_RELEASE@`, `@SPIRA_RUN@`, `@SPIRA_TOML@`, `@SPIRA_PROD_ROOT@` and others) that are
filled from configuration at install time, and the installed unit name carries the instance suffix (for
example `spira-runtime-<instance>.service`).

Every service sets `PATH` outright to `<release>/bin:<release>/spira:<tool environment>:...`, so each
program a unit runs resolves to the release the unit was rendered for. Most services append their output to a
log file under `<run>`.

Which templates a host installs is decided by the manifest in the `install` crate
([install/README.md](../install/README.md)). For how the units fit around the Rust programs, see
[scripts, units and workflows](../docs/components/scripts-units-and-workflows.md).

## Units

"Enabled" means the unit starts with the user manager (or at boot for a system unit). "On demand" means
nothing enables it; something else starts it when needed.

| Template | Runs | Type | Started by | Scope |
|---|---|---|---|---|
| `spira-runtime.service` | `spira-runtime serve`, the scheduler that hosts the loop's tasks. It sends watchdog pings; 30 seconds without one restarts it. | service (`notify`, always restarted) | enabled | user |
| `spira-cockpit-snapshot.service` | `cockpit-snapshot`, which publishes `cockpit/snapshot`, the ops document and the `slots` rows, and keeps its own pulse under `<run>` for the readers of its liveness. | service (`simple`, always restarted) | enabled | user |
| `spira-broker.service` | `mosquitto -c <run>/mosquitto.conf`, the message broker on a Unix socket. Every activation restarts it; its retained values persist. | service (`notify`, always restarted) | enabled | user |
| `lc-serve.service` | `spira-lc serve <runtime-dir>/spira-lc/sock`, the lifecycle store's service as the operator's own user. Runs only when the store path exists. | service (`notify`, restarted on failure with no start limit) | enabled, unless the system-user variant is installed | user |
| `spira-lc.service` | `spira-lc serve` as its own Unix user `spira-lc`, with the store credential readable only to that user. | service (`simple`, restarted on failure with no start limit) | the root installer's `--system-user` phase enables it | system |
| `dolt-beads.service` | `dolt sql-server` over the store's data directory. Before start it runs `store-persist restore`; it is `active` only once Dolt has bound its unix socket (`store-persist await-socket`). The start fails as soon as the server's main process exits, or when that step cannot watch it; `TimeoutStartSec` bounds a server that stays up and never binds. Dolt reads `<run>/dolt-beads.yaml`, derived at every start from the operator's `dolt-server.yaml` (only `archive_level` is ever set there, to 0; add the unit's socket only when his names none), so edit his file, not the copy; after stop, `store-persist pass --offline`. Refuses a manual stop. | service (`exec`, always restarted) | enabled when a Dolt data directory is configured | user |
| `dolt-persist.service` | `store-persist run`, which syncs a RAM-backed store into its durable copy on an interval. | service (`simple`, always restarted) | enabled when a durable copy is configured | user |
| `dolt-store-gc.service` | `spira-lc admin-store-gc`, an online collection of the live store. Up to four hours. | oneshot, on demand | the reconciler, when the store's mount runs short of space | user |
| `spira-loom.service` | `loom.sh`, which sources configuration and runs `loom`, the web read view. | service (`simple`, always restarted) | enabled | user |
| `spira-sub@.service` | `spira-sub run --as <instance name>`, one subscriber per instance name. | service template (`simple`, always restarted) | `install` enables one instance per subscriber it names | user |
| `spira-unit-run-dbus.service` | `unit-run watch`, which records one row per user-unit execution from the manager's D-Bus signals. Runs `unit-run ensure-accounting` first. | service (`simple`, always restarted) | enabled | user |
| `spira-proc-starts.service` | `proc-starts`, which counts process starts in the kernel and pushes them as metrics. Holds only `CAP_BPF` and `CAP_PERFMON`. | service (`simple`, always restarted) | the root installer's `--proc-starts` phase | system |
| `spira-metrics-vm.service` | `metrics-stack.sh vm`: the metrics store container. | service (`notify`, always restarted) | enabled | user |
| `spira-metrics-logs.service` | `metrics-stack.sh logs`: the log store container. | service (`notify`, always restarted) | enabled | user |
| `spira-metrics-collector.service` | `metrics-stack.sh collector`: the telemetry collector container. Ordered after the two stores. | service (`notify`, always restarted) | enabled | user |
| `spira-metrics-grafana.service` | `metrics-stack.sh grafana`: the dashboard container. Ordered after the two stores. | service (`notify`, always restarted) | enabled | user |
| `spira-metrics-alarms.service` | `metrics-stack.sh alarms`, which execs `incident grafana-alarms`: Grafana's alert notifications, published on the bus. | service (`simple`, always restarted) | enabled | user |
| `spira-test-docker.service` | `docker-test-daemon.sh`, which execs the host's `podman system service`: a rootless Docker-compatible socket over a store of its own, with its container database on the run root (`--transient-store`) so no podman process waits on a disk sync for it, for round tests that need a real daemon. | service (`exec`, always restarted) | enabled | user |
| `sccache-dav.service` | `sccache-dav.sh`, which runs `sccache-dav`, the shared compilation cache over WebDAV. Address and storage root are set on the unit. | service (`simple`, always restarted) | enabled when the cache address key is set | user |
| `cockpit-ensure.service` | `layout ensure`, which repairs the cockpit terminal layout. | oneshot, on demand | the scheduler's `cockpit.ensure` task | user |
| `concierge.service` | `concierge.sh start`, which brings up the Concierge session if it is gone. | oneshot, on demand | the scheduler's `concierge.ensure` task | user |
| `lc-backup.service` | `lc-backup.sh run`, the off-box backup of the stores; afterwards `lc-backup.sh explain` puts a failure's last error in the journal. Reads the upload key from an optional environment file. | oneshot | `lc-backup.timer` | user |
| `lc-backup.timer` | Fires `lc-backup.service` every five minutes. | timer | enabled | user |
| `lc-backup-drill.service` | `lc-backup.sh drill`, which restores the newest backup into a scratch directory and compares row counts; afterwards `lc-backup.sh explain-drill`. Up to eight hours, at idle priority. | oneshot | `lc-backup-drill.timer`; also release activation, when a file named in its `X-Spira-StartWhenChanged` line changed | user |
| `lc-backup-drill.timer` | Fires the drill once a week. | timer | enabled | user |

One more pair is installed but has no template here: `spira-watchdog.service` and `spira-watchdog.timer`
are rendered from code in the `install` crate. The timer is enabled, and its service restarts the scheduler
when the scheduler is wedged or absent.

## Configuration files rendered alongside

| File | What it is | Placed by |
|---|---|---|
| `mosquitto.conf` | The broker's config: one Unix-socket listener, no TCP, retained values persisted. Rendered into `<run>`. | `install` and release activation |
| `dolt-server.yaml` | The Dolt server's config: port, connection limit, long read and write timeouts, automatic collection. Copied into the data directory once and never overwritten. | `install` |
| `dovecot-tailnet.conf` | A drop-in for an existing `dovecot.service`: order it after the overlay network daemon and retry on failure. Written only where that service is installed. | `install` |

## Conventions the templates share

- **Placeholders.** `@SPIRA_PROD_ROOT@/bin/<name>` names a binary of the active release and
  `@SPIRA_PROD@/<name>.sh` or `@SPIRA_HOME@/<name>.sh` a script in its `spira/` directory.
- **Restart limits.** Long-running services carry `StartLimitIntervalSec` and `StartLimitBurst`, so a unit
  that cannot start ends in the failed state rather than looping. The exceptions never give up: the store servers
  (`lc-serve.service`, `spira-lc.service`), the scheduler (`spira-runtime.service`), the broker
  (`spira-broker.service`), Grafana (`spira-metrics-grafana.service`) and its alarm receiver
  (`spira-metrics-alarms.service`) carry `StartLimitIntervalSec=0`, so they are redriven for as long as they fail.
- **`[X-Spira]` and `X-Spira-*` lines.** These are read by the harness, not by systemd.
  `Plane=observability` marks a unit that is not part of the work path. `X-Spira-StartWhenChanged=` lists
  source paths whose change makes activation start the unit once. Activation restarts every running
  long-lived service; no key exempts one.
- **Opting out of the first run.** After an activation, `first-run.sh` starts each changed oneshot once; a
  template opts out with a line `# first-run: skip <reason>`.
