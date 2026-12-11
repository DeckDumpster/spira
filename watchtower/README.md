# watchtower

`watchtower` is the host's general-purpose watch: the collection of checks that do not belong to one
component. It has three jobs. It gathers a sweep, a one-screen reading of the whole system that the Ops
persona works from. It runs twelve narrow detectors, each of which either applies a small deterministic
remedy or raises an alarm through the `incident` library. And it publishes the `Host` section, the
host's contribution to the goodput
loop, and applies the steps that loop chooses. Two hosts call the library: the sentinel's pass runs the
detectors every pass (`sentinel/src/tower.rs`), and the scheduler hosts the `source-tower` program, which gathers the sweep's readings, and one decider per
escalation (`deciders/`). The crate builds no program.

## Interface

The detectors, by the name the sentinel runs them under (`<name>-check`):

| Detector | Finds | Does |
|---|---|---|
| `throttle` | Landing queue depth over its limit | Writes the throttle stamp while the queue drains and lifts it after; a deep queue that is not draining is raised as a stall. Reads refs in the home repository's repo-map checkout, and refuses to run when the map names none. |
| `czar-outcome` | A Czar trigger bead nobody claimed within `SPIRA_CZAR_UNCLAIMED_MINS`, or one that was handed on while its condition still stands after `SPIRA_CZAR_OUTCOME_MINS` | Raises it, as `incident:czar-unclaimed-<id>` or `incident:czar-not-cleared-<id>`. The Czar closing a trigger shows the Czar ran, not that the condition cleared. |
| `pr-stall` | A certified pr-mode bead with no pull request | A certified pr-mode bead older than the stall window: raise. |
| `lock-holders` | In a stalled queue, a held landing, gate or queue lock, unless every held lock is a live `round` verb of its repository's open round | Raises it once for the stall, naming each lock and its record (priority 1 when a recorded holder is dead or missing); clears it when the stall ends. Reads refs in the home repository's repo-map checkout, and refuses to run when the map names none. |
| `release-skew` | Running programs from a release other than the active one | Raises it. |
| `deploy-fault` | A recorded activation fault | Reads the checkout of the repository the marker's directory names from the repo map, never from `$SPIRA_REPO`. Clears a fault the release in force already contains. When it cannot tell (no row, git or `release status` cannot answer), retries nothing and raises it with the reason. Otherwise retries the build or activation at most once per interval, never repeating a failed one until the release binary or the configuration changes; raises it. |
| `sccache-wedge` | A build cache server that accepts connections and answers nothing | Stops the server and raises it. |
| `conditions` | Nine standing host conditions (below) | Raises one alarm per standing condition that no open bead holds; when the condition ends, clears the alarm and closes any open bead on its reference. |
| `dolt-drop` | A burst of dropped store client connections in the last `SPIRA_DOLT_DROP_WINDOW_MINS` minutes, outside every activation the release record shows | Raises it once; clears it when it leaves the window. |
| `slow-query` | New rows in the store's slow-query log | Raises it. A request that spent most of its time waiting for its work to begin is a pre-work stall (`REQUEST-STALLED`, or named so among the cuts), never query-attributable. |
| `drift` | Installed files that differ from the active release | Raises it. |
| `session-leftover` | A container or volume of the selected backend (podman or rootless Docker) or a user unit that names the worktree or bead of a session that has ended and whose bead has no live holder | Raises one alarm per object, `incident:session-leftover-<kind>-<object>`, naming the kind, the object, the bead and the session uuid; clears it when the object is gone or the bead has a holder again. Removes and stops nothing. |

### Host state a session leaves outside its control group

A session's unit ends with its control group, and only what is in it. Anything the session started through
a tool or fence that lands elsewhere survives it, whether it ended by finishing, by its cap, by a kill or
by a host restart. The kinds, and whether `session-leftover` covers each:

| Kind | Where it lives | Covered | Why |
|---|---|---|---|
| podman container | Its own `libpod-*.scope` under the user manager | yes | Listed with its mounts, working directory, create command and labels; named by a worktree path or bead id. |
| docker container | The rootless daemon, not the session's control group | yes | As podman, without the create command, which Docker does not record; the alarm lists it as unsupported. |
| podman or docker volume | the backend's storage | yes, by name or label | A volume that carries the bead id in its name or labels. One named by something else (a project's own short name for the work) is not attributable. |
| podman image | podman's storage | no | An image is shared and content-addressed; nothing in its definition says which session built it. |
| user unit, transient (`systemd-run --user`) | The user manager | yes | Its working directory, exec lines, environment and fragment path name the worktree or bead. |
| user unit, installed under the user's systemd config directory | That directory | yes | Its `WorkingDirectory=` and `Exec*=` lines; comments never attribute. |
| timers, paths and sockets of those units | The user manager | yes | Listed with the units. |
| files outside the worktree (config directories, caches, temp files) | The filesystem | no | There is no list of them to read, and a path is not owned by naming a bead. Disk pressure is `disk-room`'s. |
| processes a session detaches | The process table | no | Never scanned (`law-nothing-scans-the-process-table`); one that lives in a unit or container is covered as that. |

Never raised: a `spira-run-*` unit and testenv's containers and volumes (`spira-testenv*`, `spira-warm-*`,
`spira-unit-cargo-target*`), which their own components bound; an object that names no bead; a bead with no
`session` fact. A listing that cannot be read ends the pass as skipped and unobservable, never clean. At most
20 objects are newly raised per pass; the result line names the rest. `SPIRA_SYSTEMCTL` names the systemctl.

The standing conditions are `release-currency`, `failing-units`, `oom-restarts`, `pressure`, `disk-room`,
`cold-overlap`, `release-store`, `rowless-beads` and `content-drift`.

Library modules beyond the detectors: `sweep` (`collect`, `render`, `escalate`, `cfg`), `incident`
(the seam to the incident library: `Finding`, `alarm`, `alarm_if_due`, `clear`, `clear_ended`),
`host_section` and `host_real`, `pressure_topic`, `failed_units`, `cpu_throttle`, `disk_mem`, `fsstat`,
`gate_wait`, `lapsed`, `branch_guard`, `io_writers`, `ctrl_gate`, `deadline`, `env`, `lc`, `log`, `process`.

Other detector keys: `SPIRA_PR_STALL_MINS` (`pr-stall`); `SPIRA_CZAR_LABEL` and
`SPIRA_CZAR_OUTCOME_LOOKBACK_HOURS` (`czar-outcome`); `SPIRA_RELEASE_SKEW_MAX_SECS` and
`SPIRA_RELEASE_SKEW_DWARF_MAX_SECS` (`release-skew`); `SPIRA_DEPLOY_FAULT_RETRY_SECS` (`deploy-fault`);
`SPIRA_SCCACHE_WEDGE_MINS` (`sccache-wedge`); `SPIRA_DOLT_DROP_PER_MIN` and `SPIRA_DOLT_DROP_WINDOW_MINS` (`dolt-drop`);
`SPIRA_SLOW_QUERY_MS` and `SPIRA_SLOW_QUERY_LOG` (`slow-query`); `SPIRA_CONDITIONS_MAX_FILE` (the number
of conditions raised per pass). The sweep's own limits include `SPIRA_DRAIN_WARN_MINS`,
`SPIRA_UNSENT_WARN_H`, `SPIRA_CLOSED_STRANDED_WARN_H`, `SPIRA_FAILED_UNITS_WARN_MINS`,
`SPIRA_IDLE_WHILE_READY_N`, `SPIRA_DISK_WARN_PCT` and `SPIRA_MEM_WARN_MB`.

Topics: `host/pressure`, published when a pressure reading crosses its line. Alarm topics go through the
incident library.

"Raises" in this document means the incident library's `alarm`: a retained alarm topic for the reference,
announced once a day while it stands. A bead is filed only when the reference already has a closed bead.
References all begin `incident:`, for example `incident:queue-throttle-stall`,
`incident:failed-unit-<unit>`, `incident:release-skew`.

## State it owns

| File | Contents |
|---|---|
| `<run>/queue-throttled`, or the path in `SPIRA_THROTTLE_STAMP` | Present while the landing queue is throttled. |
| `<queue dir>/<repo>/deploy-fault` | Read, and removed when the fault clears. |
| `<run>/deploy-fault-retry.<repo>`, `<run>/deploy-fault-blind.<repo>` | The last retry of a standing fault, and why the last pass could not judge it. |
| `<run>/lapsed/` and `<run>/lapsed.swept` | Leases found lapsed, and the time of the last sweep written. |
| `<run>/cpu-throttle.state`, `<run>/release-skew.since` | Previous readings the sweep and the skew detector compare against. |
| `<run>/slow-queries.offset`, `<run>/slow-queries.quiet-since` | The byte offset read in the slow-query log, and since when it has been quiet. |
| `<run>/conditions/unit-drift.list` | The unshipped unit files `drift` last raised; a different list is raised at once. |
| `<run>/conditions/pressure-band.json` | The band last published on `host/pressure`. |
| `<run>/conditions/<name>.state` for `disk-fill`, `io-writers`, `rowless`, `content-drift`, `oom-restarts` | Previous readings of those probes. |
| `<run>/conditions/{pending,filed,unread}/<probe>/<key>` | Per standing condition: since when it stands, the reference raised for it, and the last store error logged. |
| The `Host` section in the store | Disk room, memory, pressure and gate slot count, with their conditions. |

## How it works

### The sweep

`source-tower`'s `gather::collect` gathers every field under a per-probe deadline, so one slow source cannot stall the whole
reading; a field that could not be read renders as `?`, never as zero. `render` lays the fields out as
text. The `report` decider says the answer retained on `persona/ops/pass`: when nothing needs
attention it is `nominal`; otherwise it is `wanted` with the full reading as its prompt, and the task raises what `escalate::thresholds` finds (a
drain that has not finished, the oldest unsent outbound message, unadopted refs, a pending hotfix, batches
stranded or open too long, closed beads stranded, a silent or slow gate, and a rune reporting idle while
work is ready) and, by the `failed_units` rule, failed units. A nominal sweep raises nothing. A sweep that is
not halted clears the alarms whose condition `escalate::ended` positively reads as ended.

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
| `pressure` | The temp filesystem has less free than the floor, or is a tmpfs holding more than a share of memory; or the `full avg60` pressure reading for io or memory has been at the line for the sustain period. A temp filesystem smaller than the floor is not reported: no pass could clear it. | `SPIRA_TMPFS_SHED_FREE_MIB`, `SPIRA_TMPFS_HELD_MAX_PCT`, `SPIRA_PSI_FULL_AVG60`, `SPIRA_PSI_SUSTAIN_SECS` |
| `disk-room` | A watched filesystem is under the free floor, or its free space fell without recovery across the fill window by at least what is left. Watched are the filesystems holding root, the run directory, the dwarf build base, the hand-build target roots, the store's data directory and the paths in `SPIRA_DISK_WATCH_PATHS`, one reading per device. | `SPIRA_DISK_FLOOR_PCT`, `SPIRA_DISK_FILL_HOURS` |
| `cold-overlap` | Two or more cold builds hold the cold-build pool while io pressure is at the line. | `SPIRA_PSI_FULL_AVG60`, `SPIRA_PSI_SUSTAIN_SECS` |
| `release-store` | The release store holds more trees than pruning keeps plus a slack. | `SPIRA_RELEASES_KEEP`, `SPIRA_RELEASE_STORE_SLACK` |
| `rowless-beads` | Open beads have no lifecycle row. Between full sweeps only beads created since the last check, and those already flagged, are looked up. | `SPIRA_ROWLESS_SUSTAIN_SECS`, `SPIRA_ROWLESS_FULL_SWEEP_SECS`, `SPIRA_ROWLESS_CAP` |
| `content-drift` | More beads than a slack are open in content while their lifecycle says they should be closed. Only beads with a lifecycle event since the last pass, and those still drifted, are read. | `SPIRA_CONTENT_DRIFT_SUSTAIN_SECS`, `SPIRA_CONTENT_DRIFT_SLACK` |

`disk-room` reports a fill only when the samples cover the whole fill window and free space did not
recover anywhere in it (a rise past 1% of the filesystem is an eviction), and the window's loss is at least
what is left. A pool that fills and is evicted in cycles never reports one; the free floor still does.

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

While the world is halted, the sentinel runs no check. A subject suspended in the control file is
declined by `ctrl_gate` before its detector acts.

### The Host section

`host_section` builds the section from the same readings and publishes it.

## How it fails

| Trigger | Result |
|---|---|
| A probe passes its deadline | The field renders `?`, the sweep logs `slow probe(s) rendered ?`, and an escalation that needs the field neither raises nor clears. |
| World halted | Every detector logs `<check> skipped — world is halted`. The sweep still gathers, logs `halted since ... — sweep skipped`, writes nothing, raises nothing and clears nothing. |
| A config key does not resolve when building the sweep | The sweep is refused, naming the key. |
| The sweep cannot be said on the broker | The `source-tower.prompt` request fails and the lapse marker does not advance. |
| The incident library cannot raise (broker refuses, lock busy, bead store port unavailable) | `watchtower: not filing <title>: <error>`. Nothing is kept by the detector; a standing condition is raised again on a later pass because the alarm was not recorded. |
| A finding's cause is suspended in the control file | Logged and not raised. |
| A clear fails | `<reference> ended but was not cleared: <error>`; the alarm stays listed and is tried again. |
| The store does not answer whether a bead holds a condition | Logged once per distinct error; the condition is neither raised nor closed. |
| The store is unreachable for `throttle`, `pr-stall` or `czar-outcome`; units cannot be listed for `release-skew` | The check logs `skipped` with the reason and changes nothing. |
| An activation retry cannot proceed (release not accepted, lock held, the retry fails) | The reason is logged and carried in the alarm; the fault marker stays. |
| Units cannot be listed | `sccache-wedge` logs skipped and clears nothing. |
| No slow-query log | `slow-query-check — no slow-query log`; an offset beyond the file restarts from zero. |
| The pressure band cannot be recorded, or a pressure file lacks its line | An error naming the file; with the broker down the pass returns and a later pass publishes the crossing. |

## How it is tested

Every module has unit tests on scripted readings and temp directories; raises and clears are captured by a
per-thread recorder in `incident.rs` in place of a broker. The larger sets: `probes` (60), `sweep/render`
(22), `sweep/escalate` (19), `sweep/collect` (19), `pr_stall` (18), `release_skew` (16), `czar_outcome` (15),
`slow_query` (15), `cpu_throttle` (12), `failed_units` (12), `gate_wait` (11), `throttle` (11), `drift` (10),
`branch_guard` (9), `incident` (5), `conditions` (8).

Integration tests need the `integration` feature:

| File | Covers |
|---|---|
| `tests/alarm_in_process.rs` | A held condition starts no program, is noted once and still clears. |
| `tests/conditions_on_store.rs` | A standing condition is raised once when the store holds no item for it and never when it holds one. |
| `tests/pressure_topic.rs` | Against a test broker: a crossing published once, a new process republishing the recorded band, a stopped broker not blocking the pass, and a malformed pressure file refused. |
| `tests/sweep_yield.rs` | The rendered sweep counts the reds recorded under its run directory. |
| `tests/no_fork_edges.rs` | No unmarked launch of a harness program remains in the source. |

Remedies against a real forge, cache server, unit manager or process table are not exercised; `host_real`
has one unit test.
