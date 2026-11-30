# gate-diag

`gate-diag` turns the result directory of a finished test batch into reports a person and a machine can read.
A batch run by [`testenv`](../testenv/README.md) leaves one result file and one output file per suite;
`gate-diag` reads them and produces a JSON-lines summary, a JUnit file, and a printed diagnosis of each red.
It exists so that the cause of a red run is visible without opening per-suite logs. It is a report, not a
check: it never re-runs a suite and never changes a result already on disk. `testenv` runs it on a batch that
ended red, and the continuous-integration workflow runs it after its suites step through the wrapper script
`spira/gate-diag.sh`. It uses the `testenv`
library to read results and the [`gate`](../gate/README.md) library to send test events. See
[Gates and tests](../docs/components/gates-and-tests.md).

## Interface

One program: `gate-diag [--home <dir>] <results-root>`.

Config keys: `SPIRA_BATCH_TAIL_LINES` (how many trailing lines of a red suite's output to print) and
`SPIRA_SUITE_TIMEOUT` (the time limit quoted for a suite that died, when the suite's source declares none in
a `# timeout: <seconds>` comment). From the environment it reads `GITHUB_ACTIONS` (print annotations) and
`GITHUB_STEP_SUMMARY` (a file the summary table is appended to).

It pushes metrics named `spira_gate_diag_*` and sends one `test.result` record per test case, with the tier
`suite` and the id `<suite>::<case>`, to the log collector. The record's `source` is `gate` when the
environment names a gate branch and `local` otherwise; its tree and input hash are the `tree=` value of the
results root's `batch.meta`. When the batch belongs to a round, the round sends those records itself and
`gate-diag` does not.

## State it owns

It writes into the results root it is given, and owns nothing else:

| File | Content |
|---|---|
| `results.jsonl` | One JSON object per test case of every suite, green or red, rewritten on each run. After a red batch it also gains one row per red or flaky suite with the case `(verdict)` and the status `red-red` or `red-green`. |
| `junit.xml` | The same cases grouped by suite. |
| `red-suites.json` | Written only when something is red or faulted: the lists `red`, `flaky` and `fault` with `red_count` and `fault_count`. It carries every red, where a workflow step shows only a limited number of annotations. |

## How it works

The program lists the result files in the results root and one directory level below it, so the same
program serves a single batch directory and a root that holds several. It reads each suite's result line
(status, seconds, exit code) and its output file.

It first writes `results.jsonl` and `junit.xml` for every suite, whatever its outcome. It then collects the
suites whose status is `red` or `timeout`, and separately those whose status is `fault` (the runner lost the
suite's exit status, which says nothing about the suite). With neither, it prints
`gate-diag: all suites passed or skipped` and stops.

Each red suite is classified by a second result, if a serial retry pass left one in the sibling directory
`<results-root>-retry`:

| Retry result | Class | Printed as |
|---|---|---|
| `ok` | flaky | `red-green (flake)` |
| `red` or `timeout` | red | `red-red` |
| none, or anything else | red | `red` |

A faulted suite gets no retry class. For each red or faulted suite the program prints a block: the lines of
its output that report a failure, then the last `SPIRA_BATCH_TAIL_LINES` lines. Failure lines are those
starting with `  FAIL  `, `FAIL:`, `FAIL ` or `not ok `; when there are none, any line containing `FAIL` or
`not ok`. The one-line cause in the summary is the first such line. A suite that printed no such line is
described from facts instead: its exit code, its seconds against its declared time limit, and either
`no output` or its last non-empty line.

Under GitHub Actions each block is a collapsible group followed by one error annotation on the suite's file;
otherwise it is a plain block. A markdown table of the suites, with duration, class and cause, is printed
last and appended to the step summary when there is one.

## How it fails

- No results root argument is a usage error, exit 1. So is a harness directory that cannot be located.
- A config key that cannot be resolved stops the program, exit 1, before it reads anything.
- Once those pass, the exit code is always 0: red suites are reported, not judged. A results root that does
  not exist or holds no result files is reported as `all suites passed or skipped`, so a caller must not read
  that line as proof that a batch ran.
- A result file that cannot be read counts as red in `results.jsonl`; a line of `results.jsonl` that does not
  parse is left out of `junit.xml`.
- A failure to reach the collector or the metrics endpoint does not change the exit code; the reports are
  still written, and records that could not be sent are counted on standard error.

## How it is tested

Unit tests in `src/tests.rs` cover the pure functions of `engine.rs`: failure-line extraction, the declared
time limit and its fallback, retry classification, the summary row, the annotation text, and the JSON and
JUnit builders including escaping. Tests in `main.rs` run a whole diagnosis through a fake of the `World`
trait in `ports.rs`, send records to a fake collector (including the round case, which sends none), and
check that the workflow still runs the diagnostics and uploads the results whatever the batch did. `real.rs`,
which reads a real results directory, is exercised only through `testenv` and the workflow.
