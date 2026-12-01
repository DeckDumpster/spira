# watchtower

`watchtower` is the host's general-purpose watch: the collection of checks that do not belong to one
component. It has three jobs. It gathers a sweep, a one-screen reading of the whole system that the Ops
persona works from. It runs twelve narrow detectors, each of which either applies a small deterministic
remedy or raises an alarm through the `incident` library. And it publishes the `Host` section, the
host's contribution to the goodput
loop, and applies the steps that loop chooses. Two hosts call the library: the sentinel's pass runs the
detectors every pass (`sentinel/src/tower.rs`), and the scheduler's `watch.tower` task runs the sweep every
30 minutes (`spira-runtime/src/tasks/d/watch_tower.rs`). The `watchtower` program exposes the same entry
points to a shell.

## Interface

Program `watchtower`:

| Invocation | Purpose |
|---|---|
| `watchtower` | Run the sweep and its escalations. |
| `watchtower --show` | Gather and print the sweep; change nothing. |
| `watchtower --<name>-check` | Run one detector. |

An unknown argument exits 2.

The detectors, by flag name:

| Detector | Finds | Does |
|---|---|---|
| `throttle` | Landing queue depth over its limit | Writes the throttle stamp while the queue drains and lifts it after; a deep queue that is not draining is raised as a stall. |
| `czar-outcome` | A Czar trigger bead nobody claimed within `SPIRA_CZAR_UNCLAIMED_MINS`, or one that was handed on while its condition still stands after `SPIRA_CZAR_OUTCOME_MINS` | Raises it, as `incident:czar-unclaimed-<id>` or `incident:czar-not-cleared-<id>`. The Czar closing a trigger shows the Czar ran, not that the condition cleared. |
| `pr-stall` | A pull request that is not progressing | Red checks: raise. Auto-merge off: raise once per repository. Conflicting: requeue. Otherwise arm auto-merge. |
| `lock-holders` | A process holding a queue lock file open | Raises it, naming the process. |
| `release-skew` | Running programs from a release other than the active one | Raises it. |
| `deploy-fault` | A recorded activation fault | Retries the activation at most once per interval; raises it. |
| `sccache-wedge` | A build cache server that accepts connections and answers nothing | Stops the server and raises it. |
| `load-fence` | Build processes with no owning dwarf or gate | Renices them and sets idle IO priority. |
| `conditions` | Nine standing host conditions (below) | Raises one alarm per standing condition that no open bead holds; when the condition ends, clears the alarm and closes any open bead on its reference. |
| `dolt-drop` | A burst of dropped store client connections | Raises it. |
| `slow-query` | New rows in the store's slow-query log | Raises it. |
| `drift` | Installed files that differ from the active release | Raises it. |

The standing conditions are `release-currency`, `failing-units`, `oom-restarts`, `pressure`, `disk-room`,
`cold-overlap`, `release-store`, `rowless-beads` and `content-drift`.

Library modules beyond the detectors: `sweep` (`collect`, `render`, `escalate`, `moot`, `cfg`), `incident`
(the seam to the incident library: `Finding`, `alarm`, `alarm_if_due`, `clear`, `clear_ended`),
`host_section` and `host_real`, `pressure_topic`, `failed_units`, `cpu_throttle`, `disk_mem`, `fsstat`,
`gate_wait`, `lapsed`, `branch_guard`, `io_writers`, `ctrl_gate`, `deadline`, `env`, `lc`, `log`, `process`.

Other detector keys: `SPIRA_PR_STALL_MINS` (`pr-stall`); `SPIRA_CZAR_LABEL` and
`SPIRA_CZAR_OUTCOME_LOOKBACK_HOURS` (`czar-outcome`); `SPIRA_RELEASE_SKEW_MAX_SECS` and
`SPIRA_RELEASE_SKEW_DWARF_MAX_SECS` (`release-skew`); `SPIRA_DEPLOY_FAULT_RETRY_SECS` (`deploy-fault`);
`SPIRA_SCCACHE_WEDGE_MINS` (`sccache-wedge`); `SPIRA_LOAD_FENCE_COMMS` and `SPIRA_LOAD_FENCE_OWNER_MARK`
(`load-fence`); `SPIRA_DOLT_DROP_PER_MIN` and `SPIRA_DOLT_DROP_WINDOW_MINS` (`dolt-drop`);
`SPIRA_SLOW_QUERY_MS` and `SPIRA_SLOW_QUERY_LOG` (`slow-query`); `SPIRA_CONDITIONS_MAX_FILE` (the number
of conditions raised per pass). The sweep's own limits include `SPIRA_DRAIN_WARN_MINS`,
`SPIRA_UNSENT_WARN_H`, `SPIRA_CLOSED_STRANDED_WARN_H`, `SPIRA_FAILED_UNITS_WARN_MINS`,
`SPIRA_IDLE_WHILE_READY_N`, `SPIRA_DISK_WARN_PCT`, `SPIRA_MEM_WARN_MB` and `SPIRA_WATCH_PROMPT_FILE`, the
path of the sweep file.

Topics: `host/pressure`, published when a pressure reading crosses its line. Alarm topics go through the
incident library.

"Raises" in this document means the incident library's `alarm`: a retained alarm topic for the reference,
announced once a day while it stands. A bead is filed only when the reference already has a closed bead.
References all begin `incident:`, for example `incident:queue-throttle-stall`,
`incident:pr-stall-checks-red:<repo>:<n>`, `incident:failed-unit-<unit>`, `incident:release-skew`.

## State it owns

| File | Contents |
|---|---|
| `<run>/ops-sweep-prompt.txt` | The sweep as the Ops persona reads it. |
| `<run>/queue-throttled`, or the path in `SPIRA_THROTTLE_STAMP` | Present while the landing queue is throttled. |
| `<queue dir>/<repo>/deploy-fault` | Read, and removed when the fault clears. |
| `<run>/lapsed/` and `<run>/lapsed.swept` | Leases found lapsed, and the time of the last sweep written. |
| `<run>/failed-units.state` | First-seen time and invocation per failed unit, so each failure is escalated once. |
| `<run>/cpu-throttle.state`, `<run>/release-skew.since` | Previous readings the sweep and the skew detector compare against. |
| `<run>/slow-queries.offset`, `<run>/slow-queries.quiet-since` | The byte offset read in the slow-query log, and since when it has been quiet. |
| `<run>/conditions/pressure-band.json` | The band last published on `host/pressure`. |
| `<run>/conditions/<name>.state` for `disk-fill`, `io-writers`, `rowless`, `content-drift`, `oom-restarts` | Previous readings of those probes. |
| `<run>/conditions/{pending,filed,unread}/<probe>/<key>` | Per standing condition: since when it stands, the reference raised for it, and the last store error logged. |
| The `Host` section in the store | Disk room, memory, pressure and gate slot count, with their conditions. |

## How it works

### The sweep

`sweep::collect` gathers every field under a per-probe deadline, so one slow source cannot stall the whole
reading; a field that could not be read renders as `?`, never as zero. `render` lays the fields out as
text. When nothing needs attention the sweep is one line beginning `SWEEP:NOMINAL`; otherwise it is the
full reading. After a full reading is written, `escalate` raises the conditions the sweep itself owns:
failed units, a
drain that has not finished, the oldest unsent outbound message, unadopted refs, a pending hotfix, batches
stranded or open too long, closed beads stranded, a silent or slow gate, and a rune reporting idle while
work is ready. A nominal sweep raises nothing. Every sweep that is not halted clears the alarms whose
condition it positively shows ended.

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
| Depth at or over the limit, and no landing within that time, or the time unknown | Write no stamp; raise `incident:queue-throttle-stall`. An unknown drain is read as no drain. |
| Stamp present and depth under `SPIRA_QUEUE_THROTTLE_RELEASE_AT` | Remove the stamp and raise `incident:queue-throttle-lifted`, which the next quiet pass ends. |
| `SPIRA_QUEUE_THROTTLE_OVERRIDE` is `off` | Remove the stamp and end all three alarms. |

The gap between the two depth limits is the hysteresis. A depth that could not be read skips the pass.

The `conditions` detector is shaped differently because its nine probes describe states, not events. Each
probe returns `Standing`, `Holding` or `Unknown`. Once a condition has stood for its sustain period,
`conditions::reconcile`
asks the store whether an open bead holds its reference and raises the alarm only when none does, at most
a configured number per pass. When a raised condition is no longer in the reading it clears the alarm and
closes any open bead on the reference. For `Unknown` it does neither: a probe that could not be taken
never clears anything.

What each probe reads:

| Condition | Stands when | Keys |
|---|---|---|
| `release-currency` | A unit in `SPIRA_RELEASE_CURRENCY_UNITS` renders a release other than the active one, or renders the active one while its main process runs from another, for the stale period. A process whose executable is byte-identical to the active release's is current. | `SPIRA_RELEASE_STALE_SECS` |
| `failing-units` | A harness unit has failed a number of consecutive invocations. Its reference, `incident:failed-unit-<unit>`, is the one the sweep uses, so the two raise one alarm. | `SPIRA_FAILED_UNIT_RUNS` |
| `oom-restarts` | A restarting unit in `SPIRA_OOM_UNITS` was stopped by the out-of-memory killer within the hold period. | `SPIRA_OOM_HOLD_SECS` |
| `pressure` | The temp filesystem has less free than the floor, or holds more than a share of memory; or the `full avg60` pressure reading for io or memory has been at the line for the sustain period. A temp filesystem smaller than the floor is not reported: no pass could clear it. | `SPIRA_TMPFS_SHED_FREE_MIB`, `SPIRA_TMPFS_HELD_MAX_PCT`, `SPIRA_PSI_FULL_AVG60`, `SPIRA_PSI_SUSTAIN_SECS` |
| `disk-room` | A watched filesystem is under the free floor, or its free space is trending to empty within the fill bound. Watched are the filesystems holding root, the run directory, the dwarf build base, the hand-build target roots, the store's data directory and the paths in `SPIRA_DISK_WATCH_PATHS`, one reading per device. | `SPIRA_DISK_FLOOR_PCT`, `SPIRA_DISK_FILL_HOURS` |
| `cold-overlap` | Two or more cold builds hold the cold-build pool while io pressure is at the line. | `SPIRA_PSI_FULL_AVG60`, `SPIRA_PSI_SUSTAIN_SECS` |
| `release-store` | The release store holds more trees than pruning keeps plus a slack. | `SPIRA_RELEASES_KEEP`, `SPIRA_RELEASE_STORE_SLACK` |
| `rowless-beads` | Open beads have no lifecycle row. Between full sweeps only beads created since the last check, and those already flagged, are looked up. | `SPIRA_ROWLESS_SUSTAIN_SECS`, `SPIRA_ROWLESS_FULL_SWEEP_SECS`, `SPIRA_ROWLESS_CAP` |
| `content-drift` | More beads than a slack are open in content while their lifecycle says they should be closed. Only beads with a lifecycle event since the last pass, and those still drifted, are read. | `SPIRA_CONTENT_DRIFT_SUSTAIN_SECS`, `SPIRA_CONTENT_DRIFT_SLACK` |

The fill rate of `disk-room` is the least-squares trend of free space over the samples of the fill window
plus the current reading, so a fall that the rest of the window makes good is not a fill.

Io pressure does not stand while build work explains it (`io_writers`). Between two passes the probe
compares the bytes written by build writers with the bytes the host wrote. Build writers are the gate
worker, round, image-build, landing and build-cache server units, round and gate scopes, and any unit
hosting `cargo`, `rustc` or `rust-lld`. The stall is explained when those wrote at least 1 MiB and more
than half of the host's total. A stuck build writes nothing and another writer carrying the host leaves
them the minority, so neither is excused; no earlier sample within the sustain period, or unreadable
counters, explain nothing either. An explained pass raises nothing and restarts the sustain period, and a
condition already raised stays (`Holding`) until pressure falls or the stall goes unexplained. Memory
pressure is never explained.

`host/pressure` is a separate reading (`pressure_topic`): the cpu `some avg300` and io `full avg300`
pressure values against `SPIRA_PRESSURE_CPU_AVG300` and `SPIRA_PRESSURE_IO_AVG300`. A value is published
only when either reading changes side of its line; the band the broker took is kept in
`conditions/pressure-band.json` and published again after a reconnect. A failure here is logged and never
fails the pass.

A probe's state file is written only when its bytes would change. What moves on every pass is carried in
memory by the process that runs the passes, and the files only seed it after a start; the disk samples
are saved at most hourly.

While the world is halted, the sentinel runs only `load-fence`. A subject suspended in the control file is
declined by `ctrl_gate` before its detector acts.

### The Host section

`host_section` builds the section from the same readings and publishes it. When the goodput loop writes an
intent against it, `host_real` applies one of three steps: shed one gate slot, restore one gate slot, or
reap the oldest tenth of stale build output. It acknowledges the intent as applied or refused.

## How it fails

| Trigger | Result |
|---|---|
| A probe passes its deadline | The field renders `?`, the sweep logs `slow probe(s) rendered ?`, and an escalation that needs the field neither raises nor clears. |
| World halted | Every detector logs `<check> skipped — world is halted`. The sweep still gathers, logs `halted since ... — sweep skipped`, writes nothing, raises nothing and clears nothing. |
| The detectors' lane (`heimdall`) is stopped on every repository | The check or sweep logs the stop and does nothing; an unreadable stop state is `refused`. |
| A config key does not resolve when building the sweep | `watchtower: FATAL: <error>`, exit 1. |
| The sweep file cannot be written | Logged; no escalation runs and the lapse marker does not advance. |
| The file named by `SPIRA_INCIDENT_SH` (or `incident.sh` on the path) is not readable | Each raise is skipped with `<path> is missing — ... not filed`, although the file is never run: raising is in-process. |
| The incident library cannot raise (broker refuses, lock busy, bead store port unavailable) | `watchtower: not filing <title>: <error>`. Nothing is kept by the detector; a standing condition is raised again on a later pass because the alarm was not recorded. |
| A finding's cause is suspended in the control file | Logged and not raised. |
| A clear fails | `<reference> ended but was not cleared: <error>`; the alarm stays listed and is tried again. |
| The store does not answer whether a bead holds a condition | Logged once per distinct error; the condition is neither raised nor closed. |
| The store is unreachable for `throttle`, `pr-stall` or `czar-outcome`; units cannot be listed for `release-skew` | The check logs `skipped` with the reason and changes nothing. |
| An activation retry cannot proceed (release not accepted, lock held, the retry fails) | The reason is logged and carried in the alarm; the fault marker stays. |
| The process table cannot be read | `sccache-wedge` reads it as healthy and clears nothing. |
| No slow-query log | `slow-query-check — no slow-query log`; an offset beyond the file restarts from zero. |
| The pressure band cannot be recorded, or a pressure file lacks its line | An error naming the file; with the broker down the pass returns and a later pass publishes the crossing. |

## How it is tested

Every module has unit tests on scripted readings and temp directories; raises and clears are captured by a
per-thread recorder in `incident.rs` in place of a broker. The larger sets: `probes` (60), `sweep/render`
(22), `sweep/escalate` (20), `sweep/collect` (19), `pr_stall` (18), `release_skew` (16), `czar_outcome` (15),
`slow_query` (15), `cpu_throttle` (12), `failed_units` (12), `gate_wait` (11), `throttle` (11), `drift` (10),
`branch_guard` (9), `incident` (9), `conditions` (8), `sweep/moot` (8).

Integration tests need the `integration` feature:

| File | Covers |
|---|---|
| `tests/alarm_in_process.rs` | A held condition starts no program, is noted once and still clears. |
| `tests/conditions_on_store.rs` | A standing condition is raised once when the store holds no item for it and never when it holds one. |
| `tests/pressure_topic.rs` | Against a test broker: a crossing published once, a new process republishing the recorded band, a stopped broker not blocking the pass, and a malformed pressure file refused. |
| `tests/stand_down.rs` | Every check stands down when the detectors' lane is stopped on every repository or the world is halted, and not while one repository still takes the lane. |
| `tests/sweep_yield.rs` | The shown sweep counts the reds recorded under its run directory. |
| `tests/no_fork_edges.rs` | No unmarked launch of a harness program remains in the source. |

Remedies against a real forge, cache server, unit manager or process table are not exercised; `host_real`
has one unit test.
