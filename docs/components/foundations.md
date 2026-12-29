# Foundations

The foundation crates are the plumbing every other part of the harness links: the seams to the operating
system, the one list of absolute paths, the scaffolding tests are written with, and the machinery that turns
what programs do into telemetry. None of them knows what a bead, a dwarf or a round is beyond a few field names
in shared record shapes. They sit at the bottom of the dependency graph, and their job is to make three
properties cheap for everything above them:

- **Simulable.** Code that takes its clock, randomness, child processes, files and sockets through
  [`ports`](../../ports/README.md) runs unchanged against the real machine or against a seeded in-memory
  stand-in.
- **Testable without residue.** Tests get scratch space, child processes, environment edits, built binaries and
  a message broker through [`testkit`](../../testkit/README.md), and a stable identity through
  [`spira-test-id`](../../spira-test-id/README.md).
- **Observable without risk.** Programs report runs, spans, log events and observation rows through
  [`spira-otel`](../../spira-otel/README.md) and [`tsd`](../../tsd/README.md). Writing telemetry never blocks
  or fails the work; reading it never mistakes "could not read" for "nothing there".

Four small programs complete the group. Three feed the observation stores from sources no single component
owns: the lifecycle audit log, the systemd user manager, and the kernel's process table. The fourth is a
watchdog supervisor.

## Members

| Crate | What it is | Document |
|---|---|---|
| `ports` | `Clock`, `Rng`, `Proc`, `Fs` and `Net` traits with real and simulated implementations; the tally of programs started; CPU and read-call charges; compare-before-write. | [ports](../../ports/README.md) |
| `system-paths` | Every absolute operating-system path the code names, as constants. | [system-paths](../../system-paths/README.md) |
| `file-watch` | inotify's interface on Linux and on a Mac, where FSEvents and kqueue are behind it. | this document |
| `spira-provider-sdk` | The versioned package a Rust executor registered with Spira builds against: bounded processes, start accounting, the Work toolkit and compile marks, the request's environment names, host paths and id rules. Its code is what the harness itself uses. | [spira-provider-sdk](../../spira-provider-sdk/README.md) |
| `spira-test-support` | The versioned package of test helpers a provider's tests share with Spira's: `TempDir`, `ChildGuard`, `write_exe`, `env`, `env_read`, `Signal`, `Deadline`, `await_file`, `alive`, `gone`, `git`, `manifest_dir`. `testkit` re-exports it. | [spira-test-support](../../spira-test-support/README.md) |
| `testkit` | Test scaffolding: the helpers of `spira-test-support`, and `bin_exe` with a staleness check, a throwaway MQTT broker, OTLP sinks. | [testkit](../../testkit/README.md) |
| `spira-test-id` | The `#[test_id(...)]` attribute that gives a test an id independent of its name. | [spira-test-id](../../spira-test-id/README.md) |
| `spira-otel` | OTLP spans, metrics and logs with bounded, lossy delivery; readers for the metrics and log stores; the shared `round.event`, `op.done` and `test.result` records; test doubles. | [spira-otel](../../spira-otel/README.md) |
| `tsd` | Observation rows in families: JSON-lines files under `<run>/tsd/` or samples in the metrics store. Programs `tsd-write` and `tsd-read`; retention; typed records. | [tsd](../../tsd/README.md) |
| `tsd-lifecycle-export` | Copies the lifecycle audit log into the `bead-stage` family and checks it has not fallen behind. | [tsd-lifecycle-export](../../tsd-lifecycle-export/README.md) |
| `unit-run` | Records each systemd user-unit execution from D-Bus signals into the `unit-run-dbus` family; a dependency-free D-Bus client. | [unit-run](../../unit-run/README.md) |
| `launchd-units` | Runs systemd unit files under launchd on a Mac. Programs `unitctl`, which also answers as `systemctl`, `systemd-run` and `systemd-notify`, and `unit-supervise`, which runs one unit. | [On a Mac](../install.md#on-a-mac) |
| `proc-starts` | Counts process starts in the kernel with eBPF and pushes them by unit, program and starter. | [proc-starts](../../proc-starts/README.md) |
| `unify` | An empty package that makes every cargo selection resolve the same dependency features. | [README](../../unify/README.md) |

## How the crates depend on each other

```
spira-provider-sdk (libc only)   spira-test-id (proc macro, dev only)   spira-test-support (libc only)
     │
system-paths
     │
   ports ──────────────┐
     │                 │
 spira-otel         testkit (dev only, also uses system-paths and spira-test-support)
     │
    tsd
     ├── tsd-lifecycle-export   (also: spira-store, spira-config)
     ├── unit-run               (also: spira-config)
proc-starts   (spira-otel, ports, spira-config, runtime)
```

`spira-provider-sdk`, `spira-test-id` and `spira-test-support` depend on nothing in the workspace, and `system-paths` only on the SDK. `tsd` must not depend on the
configuration crate, because the configuration crate depends on `tsd` to write its own rows; where `tsd` needs
a configured value it reads the environment or runs the configuration program.

## The main flows

### A program touches the machine

1. A server or task is constructed with port objects: `WallClock`, `SysProc`, `RealFs` and a real listener in
   production; `VirtualClock`, `CountingProc`, `SimFs` and `SimNet` in the simulator and in fault-injection
   tests.
2. When it starts a child, `SysProc` (or any spawn path that calls `Command::counted()`) reports the program's
   name to `ports::tally`. The scheduler makes one `Tally` for each effect it launches, named for the task and
   the effect, and carries it onto the worker thread that runs the effect, so the count lands on that effect;
   a start that arrives after the effect has been reported is filed under the same task and effect. Code that
   hands work to its own threads passes the current tally along with `in_tally`. A `Charge` collects the CPU
   time and read calls that helper threads spend for the effect.
3. When it needs a system path it joins onto a `system-paths` constant. Any other absolute literal is rejected
   by the lint program.
4. In simulation, the seed decides file latency, failures, blocking, crash points and the delivery order of
   network events, and the virtual clock advances only when the driver says so. The same seed replays the same
   history.

### A program reports what it did

1. At the top of `main` a command-line program calls one of `spira-otel`'s run helpers with its component name
   and the metrics endpoint it resolved from configuration. At exit the helper pushes one count and one
   duration sample to the metrics store, within a short deadline. A process that exits without finishing its
   run is still reported, as an unrecorded exit.
2. The lifecycle controller builds one span per call it serves and hands it to `spira_otel::Sink`. A writer
   thread posts batches to the OpenTelemetry Collector, as traces (from which the Collector derives request
   metrics) and as wide-event log records (which the Collector forwards to the log store).
3. Components that complete a heavy operation, a round event or a test call `ops::emit`, `rounds::emit` or
   build `testresult::attrs`. These push to the Collector over OTLP/HTTP.
4. A component that observes a domain fact writes a `tsd` row: through `tsd-write` from a shell script, or
   through `tsd::build_row` with `append_line` or `store::Pusher` from Rust. The family decides the
   destination: a file for families read on the landing path, the metrics store for the rest.
5. Anything delivery cannot take is counted in a process-local counter and dropped. Nothing is retried, and no
   producer waits on a store.

### The three feeders

- **Lifecycle transitions.** The runtime's world observation compares the lifecycle controller's head revision
  with the exporter's checkpoint. If the log is ahead it runs `tsd-lifecycle-export lifecycle`, which pages
  through the audit log and pushes `bead-stage` rows; if not, it calls the exporter library's `check`, which
  fails when the family trails the log by more than ten minutes.
- **Unit executions.** The user unit `spira-unit-run-dbus.service` runs `unit-run watch`. It subscribes to the
  user manager's property-change signals, folds each unit's start and end into one record, and stores it as a
  `unit-run-dbus` row, holding rows in memory while the store is down. It also publishes each end, retained, on
  `unit/<name>/ran`.
- **Process starts.** The system unit `spira-proc-starts.service` runs `proc-starts`. It attaches four kernel
  tracepoint programs, drops its capabilities, and every 20 s drains the kernel's counts, resolves cgroup ids
  to unit names and pushes cumulative series.

`unit-run watch` can be restarted at any moment: on start it reads the units the manager is running and
those that failed while it was down, and records each execution once. `proc-starts` notices when the release
it started from is no longer current and exits so that systemd restarts it on the new one.

### Someone reads it back

1. Dashboards query the stores directly. Their panel queries are pinned by tests in `spira-otel` to the query
   strings the library builds.
2. Programs read through `spira_otel::query::Store` (metrics export), `spira_otel::vlogs::Logs` (LogsQL counts)
   or `tsd::query::Source` (a family, from whichever place holds it). `tsd-read` exposes the common queries to
   shell scripts.
3. A read that cannot reach its store, gets a refusal, or finds no data in a window that must have data returns
   a named error. Alarms and reports built on these refuse to report instead of reporting an all-clear.
4. The runtime's sweep task prunes file families with `tsd::prune`, never below the longest window any reader
   uses.

### A test is written

1. The test carries `#[test_id(t......)]`, minted by the test registry. The harness lists it as
   `module::name::id`, and the `test.result` record carries that id.
2. It takes a `TempDir` for files, a `ChildGuard` for any process it starts, `env(...)` for environment edits
   and `bin_exe("name")` for a built program. `bin_exe` refuses a binary older than its sources, so a test never
   passes against yesterday's build.
3. For telemetry it points the code under test at one of the fixture sinks, or at `FakeStore`, `FakeLogs` or
   `Collector` from `spira-otel`. For messaging it starts `testkit::broker::Broker`, which runs the real
   `mosquitto` with the shipped configuration.
4. For failure behaviour it swaps in `SimFs`, `SimNet` or `CountingProc` from `ports`.

## Contracts with other groups

**What the foundations need from others**

| From | What |
|---|---|
| [Configuration and releases](configuration-and-releases.md) | Resolved values for `SPIRA_RUN`, `SPIRA_METRICS_ENDPOINT`, `SPIRA_VICTORIALOGS_URL`, `SPIRA_INSTANCE`, `SPIRA_SNAP_STALE_S` and the retention keys; the release root and its `current` link; the `spira-config get` program that `tsd` shells out to. |
| [Stores](stores.md) and [Lifecycle](lifecycle.md) | The lifecycle controller's `audits`, `audits --newest` and `admin-store sql` verbs, and the client that calls them. |
| [Runtime](runtime.md) | The unit-name grammar `proc-starts` uses to classify cgroups; the task that runs the lifecycle exporter and the one that prunes `tsd` files. |
| [Scripts, units and workflows](scripts-units-and-workflows.md) | The unit templates for the two feeders, the broker configuration `testkit` renders, the Collector configuration and dashboards that `spira-otel`'s tests pin, and the observability stack itself (Collector, metrics store, log store). |
| [Gates and tests](gates-and-tests.md) | The test registry that mints ids, and the lint rules that enforce these crates' conventions: no absolute path literal outside `system-paths`, scratch space only through `TempDir`, environment edits only through `env`. |

**What the foundations offer others**

| To | What |
|---|---|
| Every crate | Path constants; the test attribute and scaffolding; run metrics with one call at each end of `main`. |
| [Runtime](runtime.md), [Stores](stores.md), [Lifecycle](lifecycle.md), [Simulator](simulator.md) | The ports and their simulated implementations; per-effect tallies of programs started and CPU charged; the D-Bus client and signal tracker from `unit-run`. |
| [Rounds and landing](rounds-and-landing.md), [Gates and tests](gates-and-tests.md) | The `round.event`, `op.done` and `test.result` record definitions; the `cert-pass`, `land` and `loop-stop` typed rows; cgroup cost marks. |
| [Detection and repair](detection-and-repair.md), [Cockpit](cockpit.md) | Store readers that refuse by name; the `bead-stage`, `unit-run-dbus` and process-start data; the `tsd-read` queries; the `alarm-attempt` record. |
| [Messaging and law](messaging-and-law.md) | The `alarm-attempt` family that records every delivery attempt; the throwaway broker for tests. |

**Rules the rest of the code relies on**

- A telemetry write returns promptly and never returns an error the producer must handle, except the explicit
  `try_` variants and writes to a moved `tsd` family, whose row has no other copy.
- A row or record that does not fit its declared shape is refused at the writer, so readers do not need to
  defend against malformed data.
- Every producer stamps its own time and host; no reader assigns them later.
- Metric label values are bounded: operations come from a fixed list, unit names and program names have their
  per-launch parts cut off.
