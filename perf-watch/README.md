# perf-watch

`perf-watch` times a short list of read commands end to end and raises an alarm when one is slower than its
budget. Server-side timing misses what a caller actually waits for: process start, connection, queueing
behind other callers. So each probe is a real command run the way a caller would run it. Alongside the
timing, the crate samples the store's per-caller counters so a slow reading names who was loading the store
at the time. The scheduler's `watch.perf` task (`spira-runtime/src/tasks/d/watch_perf.rs`) runs the library
every five minutes. The crate builds no program.

## Interface

The library composes these alarm lines:

| Line | Meaning |
|---|---|
| `PERF SLOW <name> <ms>ms (limit <L>ms) phases ... rest=<ms>ms; slowest: <phase> <ms>ms; top callers: ...` | The probe answered and took longer than the budget. Exactly the budget is not slow. |
| `PERF UNRUNNABLE <name>: <error> (after <ms>ms; phases ...)` | The probe could not be started, exited non-zero, or gave no answer within the deadline. |
| `PERF TIMEOUT <name> timed out at <ms>ms twice in a row (limit <L>ms); top callers: ...` | Produced only when the caller marks a timing as timed out, which the scheduler task does. |

Config keys: `SPIRA_READ_WATCH_BUDGET_MS`, `SPIRA_READ_WATCH_INTERVAL`, `SPIRA_READ_WATCH_REMIND`.

The probes file has one probe per line, `<name><TAB><command>`; blank lines and lines starting `#` are
skipped. The shipped list is `spira/perf-probes`.

Library: `Probe`, `parse_probes`, `Clock`, `Runner`, `Settings`, `Health`, `Timing`, `Pass`, `due`,
`run_pass`, `settle`, `pass`, `time_probes`, `alarms`, `slow_samples`, `caller_counts`, `top_callers`,
`alarm_key`, `alarm_probe`, `append_line`, `push_timings`, `SCOPED`.

Under the scheduler, each standing alarm is held as a retained value on `watch/perf-watch/<probe>`. Probe
durations are pushed as the metric `spira_perf_watch_probe_seconds` with a `probe` label.

## State it owns

None of its own. The scheduler task keeps the health record as its carried state and appends
`<run>/perf-watch.log` (the alarm lines) and `<run>/perf-slow.log` (one row per answered probe over budget:
`<epoch>\t<probe>\t<ms>\t<phases>\trest=<ms>\t<top callers>`).

## How it works

`due` skips a pass when the health record's `pass` time is younger than the interval. The task runs the
probes and reads the stats; a probe that honours the environment variable named by
`spira_otel::run::PHASES_ENV` reports named phases on stderr, and `breakdown` adds the unclaimed remainder
and names the slowest phase in words.

After the probes, the stats command is run once. `caller_counts` sums its JSON `callers` array by
`<caller>/<verb>`, and `top_callers` turns the difference from the previous sample into calls per minute,
keeping the top three. A counter lower than its previous value is counted from zero, as after a server
restart. With no previous sample, or no usable stats output, the callers read `unknown`.

`settle` builds the alarm lines and the next health record. An alarm is identified by its first three words
(`alarm_key`). It is printed when the key is new, or when it was last printed at least the remind interval
ago; otherwise it stands silently and keeps its printed time. Only keys alarming in this pass are carried
into the new health record, so an alarm that clears is forgotten and prints at once if it returns. A timing
marked as timed out produces no line the first time; a second in a row produces `PERF TIMEOUT`.

## How it fails

A probes file with a line without a tab, without a name or without a command, or with no probes, is refused
naming the line. A probe that could not run is an alarm and is never counted as fast: it is not pushed as a
duration and not logged as slow. Stats that are not the expected JSON leave the previous sample, and the top
callers read `unknown`. A health record that does not parse reads as empty, so the pass is due and every
alarm prints.

## How it is tested

Unit tests in `src/lib.rs` use a fake `Clock` and a fake `Runner` with scripted durations, errors and stats
output. `tests/no_fork_edges.rs` (feature `integration`) scans for unmarked launches of harness programs.
The task is tested in `spira-runtime/tests/it/task_d_watch_perf.rs`.
