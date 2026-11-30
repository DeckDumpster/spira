# supervise

The `supervise` directory builds one program, `spira-supervise` (the package is also named `spira-supervise`).
It is a main-process supervisor for a systemd service that uses the watchdog protocol: it starts a child
command, tells systemd the service is ready, and then sends watchdog heartbeats only while the child is
demonstrably doing its job. "Doing its job" is defined for one child, the cockpit snapshot collector: the
snapshot file `<run>/cockpit.env` must have been modified recently. A child that is alive but hung stops
refreshing the file, the heartbeats stop, and systemd's `WatchdogSec` kills and restarts the unit. The program
reads two keys through [`spira-config`](../spira-config/README.md) and pushes run metrics through
[`spira-otel`](../spira-otel/README.md).

## Interface

```
spira-supervise <cmd> [args...]
```

| Input | Source | Meaning |
|---|---|---|
| `SPIRA_RUN` | configuration | Run directory; the watched file is `<run>/cockpit.env`. |
| `SPIRA_SNAP_STALE_S` | configuration | Age in seconds at which the snapshot counts as stale. The same key the cockpit's other staleness checks use. |
| `SPIRA_METRICS_ENDPOINT` | configuration | Where the run metric goes; optional. |
| `NOTIFY_SOCKET` | environment, set by systemd | Where `sd_notify` datagrams are sent. Absent means notifications are skipped. |
| `WATCHDOG_USEC` | environment, set by systemd when `WatchdogSec=` is configured | Watchdog period. Absent or zero means no heartbeats are sent at all. |

| Exit code | When |
|---|---|
| 0 | `SIGTERM` was received and the child has exited. |
| 1 | The child could not be spawned, exited on its own, or could not be waited on. |
| 2 | No command given, or a configuration key could not be read. |

Nothing in the shipped units starts it: no unit template under `systemd/` names it, and no script or task
runs it, so in an installation as shipped it supervises nothing. The release tooling still knows the name:
`release` fills a `@SPIRA_SUPERVISE_BIN@` placeholder in a unit template with its path and lists it among the
binaries a release must carry, and `spira/deps.toml` expects it in a release's `bin/`.

## State it owns

None. It only reads the modification time of `<run>/cockpit.env`.

## How it works

1. Read `SPIRA_RUN` and `SPIRA_SNAP_STALE_S`. Compute the ping interval: half of `WATCHDOG_USEC` when set,
   otherwise half of the stale threshold (at least one second).
2. Install a `SIGTERM` handler before spawning, so no signal is lost between the spawn and recording the
   child's pid. The handler sets a flag and forwards `SIGTERM` to the child.
3. Spawn the child with inherited standard streams, record its pid, and send `READY=1`.
4. Once a second:
   - if `SIGTERM` arrived, wait for the child and exit 0;
   - if the child has exited, report its exit code (or `signal`) on stderr and exit 1;
   - otherwise compute whether the snapshot is fresh (its age is below the threshold; a file that cannot be
     read is not fresh) and, when a watchdog period is configured, the snapshot is fresh and a ping is due,
     send `WATCHDOG=1`.

The program sends `sd_notify` datagrams itself, on a Unix datagram socket, instead of running
`systemd-notify`. systemd credits a `WATCHDOG=1` message only when the sender is the unit's main process, and a
helper process started for the purpose is not. Socket paths beginning with `@` are treated as abstract
sockets.

The invariant is that a heartbeat is evidence of progress: one is sent only when the supervised work's own
output is fresh, never merely because the supervisor is alive.

`main` wraps the whole run in `spira_otel::run::begin("supervise", ...)` and `finish`, so each service lifetime
produces one run sample with its exit code.

## How it fails

| Trigger | Message on stderr | Result |
|---|---|---|
| No command | `spira-supervise: usage: spira-supervise <cmd> [args...]` | Exit 2. |
| `SPIRA_RUN` or `SPIRA_SNAP_STALE_S` unreadable or unparsable | `spira-supervise: <config error>` | Exit 2; fix the configuration. |
| Spawn fails | `spira-supervise: spawn <cmd>: <error>` | Exit 1. |
| Child exits | `spira-supervise: child exited <code or "signal">` | Exit 1, so `Restart=` brings the pair back. |
| Snapshot stale or missing | Nothing printed | Heartbeats stop; systemd kills the unit after `WatchdogSec` and restarts it. |
| `WATCHDOG_USEC` unset | Nothing printed | No heartbeats are ever sent; the supervisor only relays `SIGTERM` and the child's exit. |

A `sendto` failure on the notify socket is ignored; a persistently undeliverable heartbeat ends the same way a
stale snapshot does.

## How it is tested

Two unit tests cover `snapshot_age_secs`: a missing file has no age, and a just-written file is a few seconds
old at most. The supervision loop, signal forwarding and `sd_notify` delivery have no automated test.
