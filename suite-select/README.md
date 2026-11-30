# suite-select

`suite-select` decides which test suites a change must run. A suite, to this crate, is a script named
`test-*.sh` directly in a repository's suite directory, carrying header comments that say which files it
covers; `suite-select` maps a diff to the suites whose coverage it touches. The harness's own tree holds no
such script: its tests are Rust tests, run as the unit and integration tiers that the
[`gate`](../gate/README.md) composes by crate, and for the harness the selection is therefore empty. The
selector still decides for any repository that has a suite directory, and two of its parts are used
regardless of suites: `check-crates`, which maps changed paths to cargo packages, and `readers`, which names
the crates a config-registry edit must test. It is used as a program by `gate.steps` and by the
continuous-integration workflow, and as a library by [`gate`](../gate/README.md),
[`testenv`](../testenv/README.md), [`spira-lint`](../spira-lint/README.md) and the round's batcher. It calls
only git. See [Gates and tests](../docs/components/gates-and-tests.md).

## Interface

One program with five verbs:

| Verb | What it does |
|---|---|
| `select (--all \| --base <ref> --head <ref> \| --files <path>)` | Print the selected suites, one per line. Options: `--repo`, `--suite-dir`, `--mode-file`, `--report-file`, `--no-all-fallback`, `--no-nocov`, `--tiers <csv>`. |
| `gate <base> <head>` | The gate's selection: select, fit to the time budget, add ejected suites. |
| `budget --budget-secs <n> [--parallel-width <n>] [--runs <n>] [--suite-dir <d>]` | Read suite names on stdin and print the ones that fit the budget. |
| `header (covers\|tier\|uc\|requires\|exclusive\|selects-on\|testenv-unmet) <file>` | Print one header field of a suite. `testenv-unmet` exits 0 when a requirement is unmet. |
| `check-crates [--repo <r>]` | Read changed paths on stdin and print the cargo packages they belong to, or `--workspace`. |

| Exit | Meaning |
|---|---|
| 0 | A selection was produced (possibly empty). |
| 1 | A changed source file is claimed by no suite. |
| 2 | Usage error. |
| 75 | The selector refused: it could not compute a selection. |

Environment and config it reads: `SPIRA_BATCH_SUITE_DIR` (default `spira`), `SPIRA_REPO`,
`SPIRA_SELECT_INERT` (default `*.md *.txt`), `SPIRA_SELECT_SOURCE` (default `spira/*.sh`),
`SPIRA_SELECT_PLUMBING`, `SPIRA_GATE_BUDGET` (default 300), `SPIRA_TESTENV_SETUP_SHARE` (default 50, clamped
to 10..90), `SPIRA_BATCH_MAXPAR`, `SPIRA_GATE_TIERS` (default `T0,T1`), `SPIRA_GATE_ALL`,
`SPIRA_GATE_EJECTED_SUITES`, `SPIRA_GATE_FILES`, `SPIRA_RUN` and `SPIRA_TIER_BUDGET_T0_MS` through
`SPIRA_TIER_BUDGET_T3_MS`.

Library modules other crates use: `select`, `gate`, `header` (the one parser of suite headers), `closure`
(a digest of everything a suite reads) and `readers` (which crates read the config registry).

## State it owns

None. It reads suite timings from `<run>/tsd/suite-timing.jsonl`, which `testenv` writes.

## How it works

Suite headers carry the data. `# covers:` lists path patterns, optionally `file#function` to claim a single
shell function. `# tier:` gives a tier from `T0` (fastest) to `T4`. `# selects-on:` names events (`added`,
`mode`) that select the suite instead of its covers. A suite with no `# covers:` line always runs.

Changed files are sorted into buckets by pattern. Inert files select nothing. Source files must be claimed.
Plumbing files are those so widely used that a change to one selects everything.

The selection runs in order:

1. With no live (non-inert) change, only the always-run suites are selected.
2. Each live file selects every suite whose covers match it. When the changed lines fall inside named shell
   functions, suites that name the file but reach none of those functions are cut. Suites that invoke a
   program built from a changed file are added (reach).
3. A changed source file that no suite claims is an error, exit 1: the branch must add coverage. A deleted
   file needs no claim.
4. A change to a plumbing file, or to a file that nothing claims and that is not source, selects every suite,
   unless the caller passed `--no-all-fallback`.
5. Suites with `# selects-on:` are added when their event occurred.
6. The result is filtered by tier, except that a suite selected by covers outranks the tier filter where the
   caller asks for that.

The `gate` verb then fits the selection to time. The suites' share of `SPIRA_GATE_BUDGET` is the budget minus
setup, where setup is the measured 90th percentile capped at `SPIRA_TESTENV_SETUP_SHARE` percent. Each suite's
cost is its 90th-percentile duration over recent runs. Suites are ranked and placed on the least loaded of
the parallel lanes. A suite that does not fit is not dropped: the verb refuses with exit 75 and names the
suites, so a pass never hides a suite that should have run. Ejected suites, the ones that removed this bead
from a round, are added after the cut and are never dropped.

## How it fails

- Exit 1 names each unclaimed source file. Add a `# covers:` line to a suite, or a new test.
- Exit 75 with a message when git cannot produce the diff, a ref does not resolve, the timing file is
  unreadable, or covered suites exceed the budget. The gate turns this into `NO_VERDICT`.
- Unreadable timing rows are skipped and counted in a log line; they do not refuse the run.
- An empty corpus selects nothing and says so on stderr. This is the normal case for the harness's own tree;
  the suites step of `gate.steps` then exits 0 without starting the runner.

## How it is tested

Unit tests beside each module use an in-memory corpus and scripted diffs. `matrix_tests` is a table of
changes against expected selections that pins the selection rules as a whole. Budget fitting is tested with
synthetic timings. Nothing here runs a suite.
