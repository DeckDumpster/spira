# gate-diag

`gate-diag` turns the result directory of a finished test batch into reports a person and a machine can read.
A batch run by [`testenv`](../testenv/README.md) leaves one result file and one output file per suite;
`gate-diag` reads them and produces a JSON-lines summary, a JUnit file, and a printed diagnosis of each red.
It exists so that the cause of a red run is visible without opening per-suite logs. The continuous-integration
workflow runs it after its suites step through the wrapper script `spira/gate-diag.sh`. It uses the `testenv`
library to read results and the [`gate`](../gate/README.md) library to send test events. See
[Gates and tests](../docs/components/gates-and-tests.md).

## Interface

One program: `gate-diag [--home <dir>] <results-root>`.

Config keys: `SPIRA_BATCH_TAIL_LINES` (how many trailing lines of a red suite's output to print) and
`SPIRA_SUITE_TIMEOUT` (used to label a suite as timed out). It pushes metrics named `spira_gate_diag_*` and
sends one `test.result` record per suite to the log collector. When the batch belongs to a round, the round
sends those records itself and `gate-diag` does not.

## State it owns

It writes two files into the results root it is given: `results.jsonl`, one JSON object per suite, and
`junit.xml`. It owns nothing else.

## How it works

The program lists the suites in the results root and reads each one's result line and output. Each suite is
classified as green, red, flaky or a harness fault. A suite that was red in the first pass and green in the
serial retry pass is flaky; red in both is red; a result that says the runner itself failed is a fault.

It then writes both report files for every suite, whatever its outcome, and prints a block per red, flaky
and faulted suite with the tail of its output. Under GitHub Actions the blocks are emitted as annotations so
they appear on the run's summary. Other tools read those annotations: [`gate-check`](../gate-check/README.md)
files beads from them.

## How it fails

- A missing or unreadable results root is a usage error with a non-zero exit.
- A config key that cannot be resolved stops the program before it reads anything.
- A failure to reach the collector or the metrics endpoint does not change the exit code; the reports are
  still written.

## How it is tested

Unit tests in `engine.rs` run the classification and rendering against in-memory result sets through the
traits in `ports.rs`, covering each class, the annotation format and the round case. Reading a real results
directory is exercised only through the workflow.
