# proc-starts

`proc-starts` counts every process start on the host and attributes each one to the systemd unit it happened
in, the program that was started and the program that started it. It exists to answer "what is forking, and
how much" for a harness whose cost is dominated by short-lived child processes, without sampling and without
tracing in user space: the counting is done inside the kernel by a small eBPF program, and a user-space loop
drains the counts every 20 seconds and pushes them to the metrics store as cumulative series. It is a
long-running system service. It also says which of the loop's work is running now, which the io pressure page
(`spira-host-io-pressure`) is quiet beside. It uses [`spira-otel`](../spira-otel/README.md) to push,
[`spira-config`](../spira-config/README.md) for the sink and release root, [`ports`](../ports/README.md) for
its clock, and the [`runtime`](../runtime/README.md) crate's unit-name parser to classify units.

## Interface

**Program `proc-starts`** takes no arguments and runs until the active release changes. `proc-starts
check-config` validates configuration and exits. Anything else prints `usage: proc-starts | check-config` and
exits 2.

**Unit.** `systemd/spira-proc-starts.service`: a system unit that runs as the harness's unit user with
`AmbientCapabilities` and `CapabilityBoundingSet` both set to `CAP_BPF CAP_PERFMON`, `NoNewPrivileges=yes`, a 5%
CPU quota, `Restart=always` with a 30 s delay, logging to `<run>/proc-starts.log`. The installer's
`--proc-starts` option installs it, which is the one step that needs root.

**Configuration.** The metrics endpoint, through `spira_config::process::metrics_sink("proc-starts")`, and the
release root.

**Series pushed** (all cumulative since the service started, except where noted):

| Name | Labels | Meaning |
|---|---|---|
| `spira_proc_starts_total` | `unit_class`, `unit`, `program`, `starter` | Forked processes, counted at their first exec, or at exit if they never exec. |
| `spira_proc_thread_starts_total` | `unit_class` | Forked threads. |
| `spira_proc_execs_total` | `unit_class` | Every exec, including one with no preceding fork. |
| `spira_proc_host_forks_total` | none | The kernel's own `processes` counter from `/proc/stat` (since boot). |
| `spira_proc_starts_dropped_total` | `reason` = `pending_full` or `counts_full` | Events the kernel program could not record because a map was full. |
| `spira_proc_starts_bpf_ns_total`, `spira_proc_starts_bpf_runs_total` | `prog` = `fork`, `exec`, `exit`, `mkdir` | Time spent in, and runs of, each kernel program. |
| `spira_proc_starts_self_cpu_seconds` | none | The service's own user plus system CPU. |
| `spira_work_running` | `kind` = `build`, `test`, `gate` or `round` | A gauge: processes doing that work now. All four are pushed, zeros included; none is pushed while work is not tracked. |

**Run file.** `<run>/proc-starts.live` holds the marked pids between a release change and the next start, which
reads and removes it.

## State it owns

- The eBPF maps it creates in the kernel while it runs: `pending`, `starts`, `threads`, `execs`, `names`,
  `dropped`, `cost`, `work_comms`, `live`. They vanish with the process.
- The committed build artefacts `bpf/proc_starts.bpf.o` and `bpf/proc_starts.bpf.manifest`, generated from
  `bpf/proc_starts.bpf.c` by `bpf/regen.sh`. The manifest records the SHA-256 of source and object, the clang
  version and the flags.

## How it works

**Start-up and privileges.** `main` checks configuration, resolves the release root, and reads `CapEff` from
`/proc/self/status`. It refuses to continue unless it holds exactly `CAP_BPF` and `CAP_PERFMON`. It then loads
the embedded object, attaches four BTF tracepoint programs, takes file descriptors to the maps, and drops every
capability (ambient, permitted, effective, inheritable). It re-reads `CapEff` and refuses to run if it is not
zero. Reading and deleting map entries through a descriptor already held needs no capability, so the drain
loop runs unprivileged.

**In the kernel.** The object is compiled once and relocated against the running kernel's type information.

| Tracepoint | Action |
|---|---|
| `sched_process_fork` | If the child is a thread, add one to `threads[cgroup]`. Otherwise store `pending[child pid] = (cgroup, starter's command name)`. |
| `sched_process_exec` | Add one to `execs[cgroup]`. If the pid is pending, add one to `starts[(cgroup, program, starter)]` with the exec'd command name, and remove it from `pending`. |
| `sched_process_exit` | If a process (not a thread) exits while still pending, count it as a start whose program is the starter's name, and remove it. |
| `cgroup_mkdir` | Record `names[cgroup id] = path` in a least-recently-used map. |

A fork is thus counted once, at the moment its program becomes known. Each program adds its own run time and
run count to a per-CPU `cost` slot. When `pending` or a count map is full, the event increments a slot of
`dropped` instead.

**Draining.** Every 20 s `run::run` asks the `Host` to drain: it walks the keys of `starts`, `threads` and
`execs` and takes each entry with a lookup-and-delete, reads `dropped` and the summed per-CPU `cost` (running
totals, not deleted), and reads `processes` from `/proc/stat`. `Totals::fold` adds the drained counts to
in-process totals; because totals live in user space, a failed push loses nothing and the next push carries
the sum.

**Running work.** A second pair of programs on the exec and exit tracepoints keeps in `live` the pids whose
exec'd command name is listed in `work_comms` (`work::COMMS`). At each drain the service reads the argv of each
such pid and `work::kind` decides whether it is a compile or image build, a test run, a gate judging a branch,
or a round; a pid that has ended is dropped. An open session, an idle gate worker and a status query are none of
these. If the kernel refuses either program the starts are still counted and no work series is pushed, so the
page fires as it would with no reporter.

**Naming the unit.** A count is keyed by cgroup id. `resolve` maps an id to a path from a cache built by
walking the cgroup filesystem (a cgroup directory's inode number is its id), re-walking at most once per drain
on a miss, and falling back to the `names` map for a cgroup that was created and removed between drains.
`classify::classify` turns the path into `(unit_class, unit)`:

| Cgroup's innermost unit | `unit_class` | `unit` |
|---|---|---|
| A runtime-launched service | The task name; for a dwarf, `dwarf-<rune>` | The class, plus `-<slot>` when the unit key begins with a numeric slot |
| A dwarf service started by name | `dwarf-<rune>` | Same |
| A round's scope | `round` | `round` |
| Any other service | The unit name with launch-specific ids cut off | Same |
| Any other scope | `scope` | The bounded scope name |
| None | `system` | The innermost slice, or `-.slice` |
| Unresolvable id | `unresolved` | `unresolved` |

Names are bounded so the label set cannot grow per launch: a unit name is cut at its first hyphen-separated
segment containing a digit, and a command name ending in `-<six or more hex digits>` (a test binary's build
hash) becomes `<stem>-*`.

**Leaving for a new release.** After each push the loop reads the release root link. When it names a different
release than at start, the loop returns and systemd restarts the service from the new release. An unreadable
link is not a change.

## How it fails

| Trigger | Message | Remedy |
|---|---|---|
| Missing capability | `proc-starts: missing CAP_BPF and CAP_PERFMON; grant it once: sudo <release>/bin/spira-install --proc-starts`; exit 2 | Run the named install step. |
| Any extra capability held | `proc-starts: holds more than CAP_BPF and CAP_PERFMON: <names>; refusing to run with them`; exit 2 | Start it from the shipped unit, not as root. |
| Capabilities remain after the drop | `proc-starts: still holds CapEff <hex> after dropping every capability; refusing to run`; exit 2 | A kernel or sandbox problem; investigate. |
| Object cannot be loaded or attached | `cannot load the bpf object: ...`, `cannot read the kernel's BTF: ...`, `cannot attach <prog> to <tracepoint>: ...`; exit 2 | Needs a kernel with BTF and these tracepoints. |
| Drain fails | `proc-starts: drain failed: <error>` in the log | The loop continues; totals are unchanged for that interval. |
| Push fails | `proc-starts: push failed: <error>` in the log | Totals are kept and pushed next interval. |
| Kernel maps full | No message; `spira_proc_starts_dropped_total` rises | Counts are lower bounds for that interval; compare with `spira_proc_host_forks_total`. |
| Service restarts | Series restart from zero | Readers must treat the series as counters with resets. |

After five start failures in 300 s systemd stops restarting the unit until it is reset.

## How it is tested

Unit tests only; none loads a program into a kernel. `run.rs` drives the loop with a fake `Host` and a
`VirtualClock`: a changed release link causes one more push and a return, an unreadable link is not a change,
and a failed push keeps totals. `caps.rs` tests the capability checks on sample status text. `classify.rs`
tests each row of the table above. `totals.rs` tests folding, the unresolved class, and the exact series names
and labels. Two tests guard the committed object: its hash and its source's hash must match the manifest, and
it must contain the tracepoint section names, the program names of the work pair and the map names. `work.rs`
classifies sample command lines, and `tests/it/` counts real processes by their `/proc` argv. The kernel programs themselves, the map
drain in `bpf.rs` and the capability drop are not covered by automated tests.
