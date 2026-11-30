# czar-pass

`czar-pass` watches the landing queue. The landing loop batches certified beads into a round, runs the gate
on the batch and lands it; when that loop stalls, deadlocks or keeps going red, nothing downstream moves.
This crate recognises a fixed set of such conditions, tries one deterministic remedy for the ones that have
one, and otherwise files an incident bead for the Czar, the persona that owns the queue. Hysteresis comes
from `reconciler-engine` and filing goes through `incident`. The scheduler's `czar` task
(`spira-runtime/src/tasks/a/czar.rs`) uses the library every 30 seconds and when landing or queue events
arrive; the `czar-pass` program runs one pass from a shell.

In the shipped configuration every class is in the shadow stage: the pass detects and logs what it would
do, and neither remedies nor files. See the stage table below.

## Interface

Program `czar-pass`:

| Invocation | Purpose | Exit |
|---|---|---|
| `czar-pass --pass` | One pass. | 0 ran or skipped; 1 failed |
| `czar-pass --lint-default <text>` | Refuse a proposed default whose text disables or relaxes a check. | 0 accepted; 1 refused |
| anything else | Prints `usage: czar-pass --pass`. | 2 |

Condition classes (`CLASSES`), the rule for each, and what the pass does when the class is in `act`:

| Class | A gap when | Remedy, then filing |
|---|---|---|
| `deadlock` | New landing-log lines contain `no suites identified; leaving batch open`. | Re-run the open batch's workflow through the forge once per streak; if no run is found or the gap persists, file. |
| `attribution-failed` | A new line reads `ejected 0, requeued <n>` with n above zero. | File. |
| `sort-failed` | A new line contains `queue_sort_rows: ranking failed`. | File. |
| `loop-stalled` | The newest `landing: pass complete` line is older than `SPIRA_LOOP_STALL_SECS`. | If the unit manager reports the landing unit failed, reset and start it once per streak; otherwise file. |
| `ci-stalled:<repo>` | The open batch's CI job has been queued longer than `SPIRA_CI_QUEUED_MAX_SECS`. | Re-run the workflow once per streak; then file. |
| `ci-red:<repo>` | The open batch's run concluded `failure` more than `SPIRA_CI_RED_MAX_SECS` ago. | File. |
| `base-red:<repo>` | A repository with an open batch has a base-branch gate run that concluded `failure`, or a base status unreadable for `SPIRA_BASE_CI_UNREADABLE_GRACE_SECS`. | File at priority 0, express, against the red repository. |
| `pool-idle:<repo>` | At least `SPIRA_QUEUE_ROUND_MIN_N` certified beads wait with no batch open, for `SPIRA_QUEUE_ROUND_STALL_SECS`. | File. |
| `reconciler-stale` | `<run>/reconciler-pass.stamp` is absent, or older than `SPIRA_RECONCILER_GRACE_SECS`. | File. |
| `starved` | Never: the class has a stage key and no detector. | None. |

Stage keys. `SPIRA_CZAR_STAGE_<CLASS>` equal to `act` lets the pass act; any other value, including empty,
is shadow.

| Key | Registered default |
|---|---|
| `SPIRA_CZAR_STAGE_DEADLOCK`, `SPIRA_CZAR_STAGE_RECONCILER_STALE` | `shadow` |
| `SPIRA_CZAR_STAGE_ATTRIBUTION_FAILED`, `_SORT_FAILED`, `_LOOP_STALLED`, `_CI_STALLED`, `_CI_RED`, `_BASE_RED`, `_POOL_IDLE`, `_STARVED` | none; resolves empty, which is shadow |

Other config keys: `SPIRA_RUN`, `SPIRA_DB`, `SPIRA_FORGE`, `SPIRA_INSTANCE`, `SPIRA_REPO_MAP`,
`SPIRA_SCOPE_LABEL`, `SPIRA_CZAR_LABEL`, `SPIRA_METRICS_ENDPOINT`, and the thresholds named above.

Library: the per-class rule functions (`deadlock`, `attribution_failed`, `sort_failed`, `loop_stalled`,
`ci_stalled`, `ci_red`, `base_red`, `pool_idle`, `reconciler_stale`), `requeued_all`, `rollup`,
`would_line`, `suite_key`, `Filing`, `tuned`, `file`, `batch_ci_status`, `rerun_workflow`.

## State it owns

| File | Format |
|---|---|
| `<run>/czar.log` | Appended. One line per class per pass, `<ISO time> CLASS=<class> DETECTED=<yes\|no> STATUS=<word> REMEDY=<name> TIER=<det\|inf> LATENCY=<n>s`, and `<ISO time> CZAR-WOULD: <class> <det\|inference> — <description>` for each shadowed action. |
| `<run>/czar-pass.lock` | Held with a non-blocking exclusive `flock` for one pass. |
| `<run>/czar-pass.swept` | The ISO time of the last completed pass; landing-log lines stamped later are new. |

It reads `<run>/landing.log` and `<run>/reconciler-pass.stamp`, and shares `<run>/reconciler-state.json`
with the reconciler for its hysteresis streaks. Under the scheduler the cursor and streaks are the task's
carried state.

## How it works

A pass reads the landing-log lines newer than its marker (with no marker, the last 200 lines), asks the
forge for the CI status of each repository's open batch, reads the certified pool depth and the
reconciler's stamp, and reduces each class to a `RawStatus` with the rule functions in `lib.rs`. Each rule
carries its own threshold and the comparison is strict: a reading exactly at the threshold is satisfied.
The engine's `step` is then applied with a grace of zero, except for `pool-idle`, `reconciler-stale` and an
unreadable base status, which use the grace periods named in the table. Per-repository classes are judged
once per repository and merged by `rollup`, which reports the first gap, else the first reading that is not
satisfied.

What happens to a gap depends on the class's stage. In shadow, the remedy or filing is replaced by one
`CZAR-WOULD` line in `czar.log`. In `act`:

1. A class with a deterministic remedy runs it once per streak and records it on the streak
   (`record_remedy`).
2. When the next pass finds the gap persisting (`remedy_failed`), or the class has no remedy, the pass
   files an incident. Queue classes file a task at priority 1 with reference `incident:queue-<name>`, where
   the name does not include how long the condition has stood. A red base files a bug at priority 0 with
   reference `incident:base-red:<repo>:<suites>`.

The program files by running the `incident` program with the per-call fields in its environment. The
scheduler task files in-process through `Filing` and `file`, which set the same fields on the incident
library's environment and mark the filing exempt from recurrence escalation.

Every pass ends by appending one `CLASS=` line per class to `czar.log` (each reading is also recorded to
the `reconciler-status` time series as it is judged), saving the streaks, writing the marker and logging
`czar pass: complete (<n>s)`.

## How it fails

| Trigger | Result |
|---|---|
| `<run>/world.halted` exists | `czar pass: skipped — world is halted`, exit 0, nothing read. |
| The `czar` lane is stopped on every registered repository | The stop is logged, exit 0, no lock taken. |
| Another pass holds the lock | `czar pass: already running — skip`, exit 0. |
| The lock file cannot be opened | `czar-pass: open lock <path>: <error>`, exit 1. |
| A config key does not resolve, or `SPIRA_RUN` is empty | `czar-pass: <error>`, exit 1. |
| Forge status, or whether a batch is open, cannot be read | The class is unobservable for that repository; it is reported in the status row and never read as clear. Only an unreadable base status is filed, after its grace. |
| The newest pass-complete timestamp does not parse | `loop-stalled` is unobservable; no restart and no filing. |
| No landing log, or no pass-complete line yet | `loop-stalled` is satisfied: a fresh install has no history. |
| The stamp file does not parse | `reconciler-stale` is unobservable and is not filed. |
| A repository has no base ref in the map | `base-red` is skipped for it. |
| The `incident` program cannot be started, or exits non-zero | Not detected: its output is discarded and the pass logs `→ inference (filed)` regardless. |
| The streak file or marker cannot be written | Ignored; the next pass re-reads the same log lines. |

## How it is tested

- `src/lib.rs`: a filing carries its own reference, repository and cause; a requeue of zero is not a failed
  attribution; thresholds are strict and absent inputs are their own case; the suite key is sorted.
- `src/main.rs`: field parsing, base-ref reduction, `read_new_lines` around the marker, each log detector
  silent and firing, a missing reconciler stamp as a gap, the stalled loop restarting only a unit reported
  failed, `--lint-default`, the lane stop taking no lock, and a scan that the source starts no harness
  program without a `FORK-EDGE:` mark.
- `src/cells.rs`: whole passes against stand-in scripts for the forge and `incident`: each threshold at its
  boundary, base-red firing at once, pool-idle waiting out its stall, every detector firing in one pass
  without masking another, an unreadable input never clear, a shadow class logging and filing nothing while
  an `act` class files, the lock and halt skips, a red base filed under one reference however often it is
  seen, and a stalled CI job re-run once and then escalated.

There is no `tests/` directory. The forge, the unit manager and the bead store are stand-ins throughout.
The task is tested in `spira-runtime/tests/it/task_a_czar.rs`.
