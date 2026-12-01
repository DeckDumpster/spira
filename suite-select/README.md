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
| `header (covers\|tier\|uc\|requires\|exclusive\|selects-on\|testenv-unmet) <file>` | Print one header field of a suite and exit 0. `testenv-unmet` prints nothing and is a predicate: exit 0 when the requirement is unmet, exit 1 when it is met or not declared. |
| `check-crates [--repo <r>]` | Read changed paths on stdin and print the cargo packages they belong to, or `--workspace`. |

`select` prints suites in the order they were selected; `gate` prints them sorted by name. Both write what
they decided and why to stderr: the fallback reasons, each suite the budget could not place with its
predicted cost, and a closing count. `--mode-file` receives the word `diff` or `all`. `--report-file` receives
one `unplaced:<file>` line for each changed file that nothing claims, and one `unclaimed:<file>` line for each
tracked `*.sh` or `*.py` file, other than a suite, that no suite's covers claim.

| Exit | Meaning |
|---|---|
| 0 | A selection was produced (possibly empty). |
| 1 | A changed source file is claimed by no suite. |
| 2 | Usage error. |
| 75 | The selector refused: it could not compute a selection. |

Environment and config it reads: `SPIRA_BATCH_SUITE_DIR` (default `spira`), `SPIRA_REPO`,
`SPIRA_SELECT_INERT` (default `*.md *.txt`), `SPIRA_SELECT_SOURCE` (default `spira/*.sh`),
`SPIRA_SELECT_PLUMBING`, `SPIRA_GATE_REPO` (default `.`), `SPIRA_GATE_BUDGET` (default 300),
`SPIRA_TESTENV_SETUP_SHARE` (default 50, clamped to 10..90), `SPIRA_BATCH_MAXPAR` (the number of parallel
lanes; default the available parallelism), `SPIRA_GATE_TIERS` (default `T0,T1`), `SPIRA_GATE_ALL`,
`SPIRA_GATE_EJECTED_SUITES`, `SPIRA_GATE_FILES`, `SPIRA_RUN` and `SPIRA_TIER_BUDGET_T0_MS` through
`SPIRA_TIER_BUDGET_T3_MS` (defaults 1000, 1000, 10000 and 60000). `header testenv-unmet` also reads
`SPIRA_IN_TESTENV`.

The default plumbing patterns are `Makefile`, `Cargo.toml`, `Cargo.lock`, `*/Cargo.toml`,
`install/src/bin/install.rs`, `systemd/*`, `spira/conf.sh`, `spira/lib.sh`, `skew/src/*`, `spira/testenv*.sh`
and `.github/*`. Patterns match as a shell `case` pattern does, so `*` crosses `/`.

Library modules other crates use: `select`, `gate`, `header` (the one parser of suite headers), `closure`
(a digest of everything a suite reads) and `readers` (which crates read the config registry).

## State it owns

None. It reads suite timings from `<run>/tsd/suite-timing.jsonl`, which `testenv` writes.

## How it works

Suite headers carry the data. `# covers:` lists path patterns, optionally `file#function` to claim a single
shell function. `# tier:` gives a tier from `T0` (fastest) to `T4`. `# selects-on:` names events (`added`,
`mode`) that select the suite instead of its covers. A suite with no `# covers:` line always runs.

The parser reads the first `# covers:` line in the file and folds in the comment lines that follow it when
they are indented by two or more blanks and are not themselves a `# word:` line. Every other field is read
only above the first line that starts with `set -`, so text in the body of a suite cannot pass for a
declaration. `# requires:` and `# selects-on:` take tokens separated by commas or blanks. The use cases a
suite claims are the covers tokens of the form `UC-<area>-NN`.

`testenv-unmet` is true for a suite that declares `# requires: testenv` unless the caller is inside the test
container. Inside means both that `SPIRA_IN_TESTENV` is `1` and that the container runtime's marker file
exists; the variable alone is not accepted, because the caller the guard binds could set it.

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
5. Suites with `# selects-on:` are added when their event occurred: an added file, or a file whose mode
   changed, matches one of the suite's plain covers patterns. Such a suite's covers claim files but never
   select it on their own.
6. The always-run suites are appended, unless the caller passed `--no-nocov`.
7. The result is filtered by tier. A suite with no declared tier passes every tier filter, and a suite
   selected by covers outranks the filter where the caller asks for that.

Some cases of step 2 and 3 need stating. A `file#function` token selects its suite only when that function
has a changed line; when none of the functions that suites name in the file changed, every suite naming a
function of the file runs, because code outside a named function cannot be narrowed. Narrowing needs a base
and a head, so `--files` does none, and a diff or file content that git cannot produce for one file widens
the selection for that file and does not refuse. A deleted file still selects the suites that name it. A
rename or copy counts as a change to both paths.

The `gate` verb is the selection a gate uses, and it never falls back to every suite. With `SPIRA_GATE_ALL=1`
it takes the whole corpus. With `SPIRA_GATE_FILES` it reads the changed paths from that file and limits the
corpus to the suites the base tree already has, so a suite the branch adds cannot select itself through its
own covers. Otherwise it selects over the diff `<base>...<head>`.

The verb then fits the selection to time. The suites' share of `SPIRA_GATE_BUDGET` is the budget minus
setup, where setup is the 90th percentile of the `setup_secs` the runner recorded on its last 20 whole-run
timing rows, capped at `SPIRA_TESTENV_SETUP_SHARE` percent; with no such row the whole share is reserved.
Setup is reserved only when `SPIRA_GATE_BUDGET` is set, which is the sign that the runner will enforce the
budget on the whole run; unset, the suites get the default budget whole. Each suite's cost is the
90th percentile of its last 20 timing rows, or its tier's cap when it has none, so an unmeasured suite is
never free. A suite with no tier, or tier `T4`, costs the `T1` cap.

Suites are ranked: tiers `T0`, `T1` and undeclared before the rest, then the suites that were red most often
in their last 20 rows (an exit of 77 is not a red), then the suites with fewer covers tokens, then suites that
name a use case, then by name. In that order each is placed on the least loaded of the parallel lanes and
kept while the lane stays within the suites' share. A suite that does not fit is not dropped: the verb
refuses with exit 75 and names the suites, so a pass never hides a suite that should have run. Ejected
suites, the ones that removed this bead from a round, are added after the cut and are never ranked or
dropped; a name on that list is used only if it is a valid suite name and the file exists in the suite
directory.

## How it fails

- Exit 1 names each unclaimed source file. Add a `# covers:` line to a suite, or a new test.
- Exit 75 with a message, `<verb>: REFUSED — <reason>`, when git cannot produce the diff or does not answer
  within five seconds, a ref does not resolve, the suite directory or a suite in it cannot be read, a suite
  declares a tier outside `T0` to `T4`, the file named by `--files` or `SPIRA_GATE_FILES` cannot be read,
  `SPIRA_GATE_BUDGET`, `SPIRA_TESTENV_SETUP_SHARE` or a tier budget is not a number, the timing file exists
  but cannot be read, or covered suites exceed the budget. The gate turns this into `NO_VERDICT`.
- A missing timing file is not a refusal: every suite then costs its tier's cap. Unreadable timing rows are
  skipped and counted in a log line; they do not refuse the run either.
- An empty corpus selects nothing and says so on stderr. This is the normal case for the harness's own tree;
  the suites step of `gate.steps` then exits 0 without starting the runner. The same step passes the
  selector's exit 1 on as a failure of the branch and turns every other non-zero exit into 75.
- `header` treats a file it cannot read as a suite with no header, so each field reads as undeclared.

## How it is tested

Unit tests beside each module use an in-memory corpus and scripted diffs. `matrix_tests` is a table of
changes against expected selections that pins the selection rules as a whole. Budget fitting is tested with
synthetic timings. Nothing here runs a suite.
