# perf-watch

`perf-watch` times a short list of read commands end to end and raises an alarm when one is slower than its
budget. Server-side timing misses what a caller actually waits for: process start, connection, queueing
behind other callers. So each probe is a real command run the way a caller would run it. Alongside the
timing, the crate samples the store's per-caller counters so a slow reading names who was loading the store
at the time. The scheduler's `watch.perf` task (`spira-runtime/src/tasks/d/watch_perf.rs`) runs the library
every five minutes; the `perf-watch` program runs one pass from a shell.

## Interface

Program:

```
perf-watch --probes FILE [--stats "CMD"] [--record FILE] [--slow-log FILE] [--health FILE]
```

`--stats` defaults to `spira-lc stats`. Exit 0 covers a pass that ran and a pass skipped as too early; a
quiet pass prints nothing. Exit 2 is every error. Alarm lines go to stdout:

| Line | Meaning |
|---|---|
| `PERF SLOW <name> <ms>ms (limit <L>ms) phases ... rest=<ms>ms; slowest: <phase> <ms>ms; top callers: ...` | The probe answered and took longer than the budget. Exactly the budget is not slow. |
| `PERF UNRUNNABLE <name>: <error> (after <ms>ms; phases ...)` | The probe could not be started, exited non-zero, or gave no answer within the deadline. |
| `PERF TIMEOUT <name> timed out at <ms>ms twice in a row (limit <L>ms); top callers: ...` | Produced only when the caller marks a timing as timed out, which the scheduler task does and the program does not. |

Config keys: `SPIRA_READ_WATCH_BUDGET_MS`, `SPIRA_READ_WATCH_INTERVAL`, `SPIRA_READ_WATCH_REMIND`.

The probes file has one probe per line, `<name><TAB><command>`; blank lines and lines starting `#` are
skipped. The shipped list is `spira/perf-probes`.

Library: `Probe`, `parse_probes`, `Clock`, `Runner`, `Settings`, `Health`, `Timing`, `Pass`, `due`,
`run_pass`, `settle`, `pass`, `time_probes`, `alarms`, `slow_samples`, `caller_counts`, `top_callers`,
`alarm_key`, `alarm_probe`, `append_line`, `push_timings`, `SCOPED`.

Under the scheduler, each standing alarm is held as a retained value on `watch/perf-watch/<probe>`. Probe
durations are pushed as the metric `spira_perf_watch_probe_seconds` with a `probe` label.

## State it owns

| File | Format |
|---|---|
| `--health` file | Lines: `pass <epoch>`, `sample <epoch>`, `count <n>\t<caller>/<verb>`, `timeout <probe>`, `alarm <epoch>\t<alarm key>`. Rewritten each pass that probes. |
| `--slow-log` file (`<run>/perf-slow.log` under the task) | Appended, one row per answered probe over budget: `<epoch>\t<probe>\t<ms>\t<phases>\trest=<ms>\t<top callers>`. |
| `--record` file | Overwritten each pass: `<probe>\t<ms>` per probe. |
| `<run>/perf-watch.log` | Written by the task: the alarm lines. |

## How it works

`due` skips a pass when the health file's `pass` time is younger than the interval. Otherwise each probe
is run and timed. The program first checks whether `systemd-run` works; if so the probe runs in its own
user scope through the shell fragment `SCOPED`, which prints `PERFWATCH_US=<microseconds>` on stderr so the
probe is charged its own time, not time lost to the caller's CPU quota. Without it the probe is run
directly and timed by the wall clock. The program sets the environment variable named by
`spira_otel::run::PHASES_ENV`, and a probe that honours it reports named phases on stderr; `breakdown` adds
the unclaimed remainder and names the slowest phase in words.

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

| Trigger | Result |
|---|---|
| An argument that is not a known flag with a value, or no `--probes` | The usage line on stderr, exit 2. |
| Probes file unreadable; a line without a tab, without a name or without a command; a file with no probes | `perf-watch: <file>: <reason>`, exit 2; no probe runs. |
| A `SPIRA_READ_WATCH_*` key that does not resolve or parse | The config error, exit 2. |
| Probe cannot be spawned | `PERF UNRUNNABLE <name>: <program>: <error>`; the other probes run. |
| Probe gives no answer in 5 s | It is killed; `PERF UNRUNNABLE <name>: <program>: no answer in 5s`. |
| Probe exits non-zero | `PERF UNRUNNABLE` with the exit status and the first 40 words of its output; exit 127 in a scope reads `not found`. |
| Stats command fails or prints something that is not the expected JSON | The pass continues; top callers read `unknown` and the previous sample is kept. |
| Health file missing or unreadable | Read as empty: the pass is due, and every alarm prints. |
| Health file unwritable | `perf-watch: <file>: <error>`, exit 2, after the alarm lines were printed. |
| Slow-log or record file unwritable | Ignored silently. |

A probe that could not run is never counted as fast: it is not pushed as a duration and not logged as slow.

## How it is tested

Unit tests in `src/lib.rs` use a fake `Clock` and a fake `Runner` with scripted durations, errors and stats
output. They cover: an alarm past the limit with its time and top callers; exactly the limit not slow; a
probe that timed itself charged its own time; the phase breakdown and slowest phase in words; an unrunnable
probe as its own alarm; a malformed probes file refused; a pass younger than the interval not probing; a
standing alarm printed once and again after the remind interval; a cleared alarm forgotten; a restarted
counter and rate scaling; no baseline giving `unknown`; one timeout paging nothing and two in a row paging
once; a timed-out probe neither pushed nor logged slow; the health file round trip; each answered probe
pushed in seconds; and the `SCOPED` fragment run under a real `bash`, keeping the exit code. One test checks
that a shipped probe is unrunnable against a store that refuses its read. `src/main.rs` has one test: a
probe that exits non-zero is an error. `tests/no_fork_edges.rs` (feature `integration`) scans for unmarked
launches of harness programs. Argument parsing, the `systemd-run` scope and the five-second kill are not
tested; the task is tested in `spira-runtime/tests/it/task_d_watch_perf.rs`.
