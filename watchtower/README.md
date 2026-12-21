# watchtower

`watchtower` is the host's general-purpose watch: the collection of checks that do not belong to one
component. It has three jobs. It gathers a sweep, a reading of the whole system. It runs narrow detectors, each of which either applies a small deterministic
remedy or raises an alarm through the `incident` library. And it publishes the `Host` section, the
host's contribution to the goodput
loop, and applies the steps that loop chooses. Two hosts call the library: the sentinel's pass runs the
detectors every pass (`sentinel/src/tower.rs`), and the scheduler hosts the `source-tower` program, which gathers the sweep's readings, and one decider per
escalation (`deciders/`). The crate builds no program.

## Interface

The detectors, by the name the sentinel runs them under (`<name>-check`):

| Detector | Finds | Does |
|---|---|---|
| `throttle` | Landing queue depth over its limit | Writes the throttle stamp while the queue drains and lifts it after; a deep queue that is not draining is not throttled. Reads refs in the home repository's repo-map checkout, and refuses to run when the map names none. |
| `deploy-fault` | A recorded activation fault | Reads the checkout of the repository the marker's directory names from the repo map, never from `$SPIRA_REPO`. Clears a fault the release in force already contains. When it cannot tell (no row, git or `release status` cannot answer), retries nothing. Otherwise retries the build or activation at most once per interval, never repeating a failed one until the release binary or the configuration changes. |
| `sccache-wedge` | A build cache server that accepts connections and answers nothing | Stops the server. |
| `drift` | Installed unit files that differ from the active release | Raises it. |

Library modules beyond the detectors: `sweep` (`collect`, `cfg`), `incident`
(the seam to the incident library: `Finding`, `alarm`, `clear`, `clear_ended`),
`host_section` and `host_real`, `pressure_topic`, `failed_units`, `cpu_throttle`, `disk_mem`, `fsstat`,
`gate_wait`, `lapsed`, `branch_guard`, `ctrl_gate`, `deadline`, `env`, `lc`, `log`, `process`.

Other detector keys: `SPIRA_DEPLOY_FAULT_RETRY_SECS` (`deploy-fault`);
`SPIRA_SCCACHE_WEDGE_MINS` (`sccache-wedge`); `SPIRA_CONDITIONS_MAX_FILE` (the number
of conditions raised per pass). The sweep's own limits include `SPIRA_DRAIN_WARN_MINS`,
`SPIRA_IDLE_WHILE_READY_N`, `SPIRA_DISK_WARN_PCT` and `SPIRA_MEM_WARN_MB`.

Topics: `host/pressure`, published when a pressure reading crosses its line. Alarm topics go through the
incident library.

"Raises" in this document means the incident library's `alarm`: a retained alarm topic for the reference,
announced once a day while it stands. A bead is filed only when the reference already has a closed bead.
References all begin `incident:`, for example `incident:queue-throttle-engaged`.

## State it owns

| File | Contents |
|---|---|
| `<run>/queue-throttled`, or the path in `SPIRA_THROTTLE_STAMP` | Present while the landing queue is throttled. |
| `<queue dir>/<repo>/deploy-fault` | Read, and removed when the fault clears. |
| `<run>/deploy-fault-retry.<repo>`, `<run>/deploy-fault-blind.<repo>` | The last retry of a standing fault; the blind file is only removed with a cleared fault. |
| `<run>/lapsed/` | Leases found lapsed. |
| `<run>/cpu-throttle.state` | Previous readings the sweep compares against. |
| `<run>/conditions/unit-drift.list` | The unshipped unit files `drift` last raised; a different list is raised at once. |
| `<run>/conditions/pressure-band.json` | The band last published on `host/pressure`. |
| `<run>/conditions/{pending,filed,unread}/<probe>/<key>` | Per standing condition: since when it stands, the reference raised for it, and the last store error logged. |
| The `Host` section in the store | Disk room, memory, pressure and gate slot count, with their conditions. |

## How it works

### The sweep

`source-tower`'s `gather::collect` reads the fields of the one part a fact asks for, under a per-probe deadline, so one
slow source cannot stall the reading; a field that could not be read reads as `?`, never as zero. The `drain` and
`idle-while-ready` deciders only take their readings, which the Grafana rules read, and `failed-unit` clears
held alarms that have ended.

### Detectors

Each detector is one function that reads, decides and acts, and returns what it did. All of them raise
through `incident::Finding`, which carries the reference, title, body, priority and repository, so
deduplication is the incident library's. A detector whose condition has positively ended calls
`clear_ended`, which clears each alarm the incident library lists for it.

The `throttle` detector is the admission gate for builders. Its depth is the number of CERTIFIED beads
whose branch still exists and whose tip is not yet on the landing ref; rows whose branch is gone or
already merged do not count. Its drain is the time since the last landing. The decision keeps two cases
apart, because throttling a queue that has stopped draining delays the repair instead of reducing load:

| Reading | Result |
|---|---|
| Depth at or over `SPIRA_QUEUE_THROTTLE_DEPTH_AT`, and a landing within `SPIRA_QUEUE_THROTTLE_STALL_MINS` | Write the stamp and raise `incident:queue-throttle-engaged`. Builders are held; other runes continue. |
| Depth at or over the limit, and no landing within that time, or the time unknown | Write no stamp. An unknown drain is read as no drain. |
| Stamp present and depth under `SPIRA_QUEUE_THROTTLE_RELEASE_AT` | Remove the stamp and raise `incident:queue-throttle-lifted`, which the next quiet pass ends. |
| `SPIRA_QUEUE_THROTTLE_OVERRIDE` is `off` | Remove the stamp and end the engaged and lifted alarms. |

The gap between the two depth limits is the hysteresis. A depth that could not be read skips the pass.

`host/pressure` is a separate reading (`pressure_topic`): the cpu `some avg300` and io `full avg300`
pressure values against `SPIRA_PRESSURE_CPU_AVG300` and `SPIRA_PRESSURE_IO_AVG300`. A value is published
only when either reading changes side of its line; the band the broker took is kept in
`conditions/pressure-band.json` and published again after a reconnect. A failure here is logged and never
fails the pass.

A probe's state file is written only when its bytes would change. What moves on every pass is carried in
memory by the process that runs the passes, and the files only seed it after a start; the disk samples
are saved at most hourly.

While the world is halted, the sentinel runs no check. A subject suspended in the control file is
declined by `ctrl_gate` before its detector acts.

### The Host section

`host_section` builds the section from the same readings and publishes it.

## How it fails

| Trigger | Result |
|---|---|
| A probe passes its deadline | The field reads `?` and the sweep logs `slow probe(s) rendered ?`. |
| World halted | Every detector logs `<check> skipped — world is halted`. The sweep still gathers, logs `halted since ... — sweep skipped`, writes nothing, raises nothing and clears nothing. |
| A config key does not resolve when building the sweep | The sweep is refused, naming the key. |
| The incident library cannot raise (broker refuses, lock busy, bead store port unavailable) | `watchtower: not filing <title>: <error>`. Nothing is kept by the detector; a standing condition is raised again on a later pass because the alarm was not recorded. |
| A finding's cause is suspended in the control file | Logged and not raised. |
| A clear fails | `<reference> ended but was not cleared: <error>`; the alarm stays listed and is tried again. |
| The store does not answer whether a bead holds a condition | Logged once per distinct error; the condition is neither raised nor closed. |
| The store is unreachable for `throttle` | The check logs `skipped` with the reason and changes nothing. |
| An activation retry cannot proceed (release not accepted, lock held, the retry fails) | The reason is logged and carried in the alarm; the fault marker stays. |
| Units cannot be listed | `sccache-wedge` logs skipped. |
| The pressure band cannot be recorded, or a pressure file lacks its line | An error naming the file; with the broker down the pass returns and a later pass publishes the crossing. |

## How it is tested

Every module has unit tests on scripted readings and temp directories; raises and clears are captured by a
per-thread recorder in `incident.rs` in place of a broker.

Integration tests need the `integration` feature:

| File | Covers |
|---|---|
| `tests/pressure_topic.rs` | Against a test broker: a crossing published once, a new process republishing the recorded band, a stopped broker not blocking the pass, and a malformed pressure file refused. |
| `tests/no_fork_edges.rs` | No unmarked launch of a harness program remains in the source. |

Remedies against a real forge, cache server, unit manager or process table are not exercised; `host_real`
has one unit test.
