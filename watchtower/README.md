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
| `czar-outcome` | A Czar trigger bead that closed while its condition still stands | Raises it. |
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

The `conditions` detector is shaped differently because its nine probes describe states, not events. Each
probe returns `Standing`, `Holding` or `Unknown`. Once a condition has stood for its sustain period,
`conditions::reconcile`
asks the store whether an open bead holds its reference and raises the alarm only when none does, at most
a configured number per pass. When a raised condition is no longer in the reading it clears the alarm and
closes any open bead on the reference. For `Unknown` it does neither: a probe that could not be taken
never clears anything.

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
