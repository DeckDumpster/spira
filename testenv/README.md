# testenv

`testenv` is the test runner. Given a branch of a repository, it builds the tree, brings up an isolated
environment, runs the selected tests in it, and reports one verdict. It exists so that every test run, whether
a dwarf's own check, a gate or a round, happens against the same fixture: a container holding an installed
copy of the harness with no network and no access to the operator's live state. The
[`gate`](../gate/README.md) calls it for the test phase, rounds call it for a whole batch, and people call it
by hand. It calls git, cargo, podman, bubblewrap, [`suite-select`](../suite-select/README.md) (as a library)
and [`test-registry`](../test-registry/README.md) (through the deny list). See
[Gates and tests](../docs/components/gates-and-tests.md).

## Interface

The crate builds four programs and a library.

### `testenv`

The default invocation is a run:

```
testenv [--mode parallel|serial] [--suites <list|->] [--profile <p>] [--with-bins] [--direct]
        [--artifacts <dir>] [--deadline <secs>] [--repeat-reason <why>] [--tests ...] [--crates ...]
        [--runner container|sandbox] [--record <path>]
        [--share-keep <key> | --share <key> | --share-publish <key>] [--report [N]] [--bare-tip]
        <branch> [<repo-name>]
```

| Flag | Effect |
|---|---|
| `--suites` | What to run. `unit-tests` runs the Rust tests of the crates the diff affects; this is the form the harness itself uses. Otherwise a comma-separated list of shell suites (`test-*.sh` in the repository's suite directory), or `-` to read the list from stdin. |
| `--mode` | Run suites in parallel (the default) or one at a time. |
| `--profile`, `--with-bins` | The cargo profile to build. The default is `dev`; `--with-bins` selects `release`. |
| `--artifacts <dir>` | Use prebuilt binaries from a directory instead of building. Excludes `--profile` and `--with-bins`. |
| `--deadline <secs>` | Bound the whole run. Suites that cannot start in time are recorded as deferred. |
| `--tests`, `--crates` | Narrow a unit run to named tests or crates. `--crates` excludes `--direct`. |
| `--runner` | Where unit tests run: the container, or a bubblewrap sandbox on the host. |
| `--record <path>` | Write a unit-run record that other tools read to show which checks ran. |
| `--share*` | Keep, reuse or publish a built fixture under a key. The three are mutually exclusive. |
| `--bare-tip` | Test the branch tip as it is, without merging it onto its landing ref. |

Other verbs:

| Verb | What it does |
|---|---|
| `test-bins <package>...` | Print the test binaries the named packages need. |
| `lint [--verify] <tip> [<repo>]` | Run the repository's lint tier and record a pass for that tip. Exit 1 red, 2 fault. |
| `owed <tip> <repo>` | Say which checks a tip still owes. |
| `preflight --suites <list> [--dir <d>]` | Check that the host has what the suites' `# host-requires:` headers name. Exit 1 missing, 2 usage. |
| `status [--json] <results-dir>` | Print the phase a run is in, from its event file. |
| `container up\|down\|exec\|probe\|tag\|image\|publish` | Manage the fixture container and its image. |
| `testdb ...` | Manage throwaway test databases (`template`, `up`, `reset`, `down`, `reap`). |
| `warm refill <slot>`, `warm sweep` | Prepare or reclaim warm slots. |
| `shots ...`, `ui <repo> [spec...]` | Screenshot and browser test tiers of a repository that declares them. |
| `wait <out>` | Wait for a detached run. |
| `plan <json>` | Internal: runs inside the container to perform setup in one call. |

The last line a run prints on stdout is its verdict:

| Line | Exit | Meaning |
|---|---|---|
| `VERDICT GREEN ...` | 0 | Every selected test passed. |
| `VERDICT RED ...` | 1 | At least one test failed. |
| `VERDICT FAULT ... reason=<r>` | 2 or 3 | The runner failed; nothing is known about the tree. |
| `VERDICT EMPTY ...` | 5 | The selection contained nothing to run. |
| (image not ready) | 66 | The container image for this tree has not been built or pulled. |

The line also carries `ran=`, and where they apply `deferred=`, `skipped=` and `cached`.

Config keys are read from the config file, not the environment. The main ones: `SPIRA_TESTENV_SCRATCH_ROOT`
(required, absolute), `SPIRA_BATCH_MAXPAR`, `SPIRA_SUITE_TIMEOUT`, `SPIRA_TESTENV_SUITE_CAP`,
`SPIRA_TESTENV_GATE_CAP`, `SPIRA_TESTENV_LOAD_WAIT`, `SPIRA_TESTENV_SLOT_WAIT`, `SPIRA_TESTENV_MAX_RUNS`,
`SPIRA_TESTENV_UNIT_RUNNER`, `SPIRA_TESTENV_WARM_SLOTS`, `SPIRA_TESTENV_SETUP_SHARE`,
`SPIRA_TESTENV_BUILD_HANG_SECS`, `SPIRA_TESTENV_PIDS_LIMIT`, `SPIRA_TESTENV_REGISTRY`,
`SPIRA_TESTENV_RESUME`, `SPIRA_VERDICT_TTL`, `SPIRA_RESULTS_KEEP_DAYS` and `SPIRA_RESULTS_PRUNE_MAX`.

### `testenv-cap`

`testenv-cap scan [--dry-run]`, `watch --interval <secs>` and `health`. It finds runs that have outlived
their cap plus a grace period, kills them, and reports on the topic `watch/testenv-cap/event`. In a running
installation the same check is made every 15 seconds by the runtime task `watch.testenv_cap`, which uses this
crate's `cap` module; no unit starts the program.

### `target-reap`

`target-reap [--dry-run] [--if-below-floor] [--worktrees <dir>] [--fraction <f> [--scratch]]` removes the
build directory of worktrees whose bead has landed, skipping any in use. Exit 0 done, 1 refused, 2 usage.

### `bd-meter`

`bd-meter --install <home>` links shims that record how long each store command takes into the file named by
`SPIRA_BD_LOG`.

## State it owns

| Path | Content |
|---|---|
| Results directory of a run | Per suite: `<suite>.result`, one line `<status> <epoch> <secs> <fingerprint> <mode> <producer> <rc>`, and the suite's output. Also `run.events`, the phase log. |
| `<scratch>/.testenv-warm-<i>` | A warm slot: a prepared worktree with `.lock` and a `.spare` marker. |
| `<run>/lint-pass/<tip>` | A record that the lint tier passed for a tip. |
| `<run>/testenv-warm.log` | Log of warm-slot refills. |
| Time-series files | `suite-timing` and `round` rows. |
| Containers and volumes | Containers labelled `spira.testenv=1`, images `spira-testenv:<tag>`, and unit build volumes `spira-unit-cargo-target-<branch key>`. |

Suite statuses in a result line are `ok`, `skip`, `red`, `timeout`, `quarantined-red`, `disabled`, `skip-req`,
`unreached`, `deferred` and `fault`.

## How it works

A run is a pipeline: resolve, acquire a worktree, select, key, check the cache, build, bring the container
up, install, run, record, judge, tear down. Its progress is appended to `run.events`, which `testenv status`
reads.

Resolve and worktree. The branch is resolved in the named repository and, unless `--bare-tip` is given,
merged onto its landing ref so that the test sees the tree as it will land. The run takes the caller's
worktree when the caller already has the tree checked out, a warm slot when one is free, or a throwaway
worktree otherwise.

Select and key. The suite list is filtered through the deny list: a disabled test is not run, and a
quarantined one runs but cannot turn the verdict red. A batch key is then computed from the repository, the
tree, the image tag, the selection, the harness, the mode, the producer and the profile. A green verdict
recorded for the same key within `SPIRA_VERDICT_TTL` is returned as `cached`. A partial result is never a
cache hit.

Build. The workspace is built with the chosen profile, or prebuilt binaries are staged from `--artifacts`. A
build that produces no output for `SPIRA_TESTENV_BUILD_HANG_SECS` is stopped with `reason=build-hang`.

Environment. The fixture container runs as an unprivileged user on an isolated network with no route out. Its
image is built from `spira/testenv/Containerfile` and tagged with a hash of everything that goes into it, so
an unchanged build closure reuses the image. Setup inside the container is done in one call (`testenv plan`):
the harness is installed, its units are placed but suspended, and test databases are created from a template.
A repository other than the harness declares its own image, entry point, runtime and tiers in
`.spira/testenv.toml`.

Run. Suites are scheduled up to `SPIRA_BATCH_MAXPAR` at a time: suites marked `# exclusive:` first and alone,
then the rest longest first, using measured durations. Each suite is bounded by `SPIRA_SUITE_TIMEOUT`. Host
load and a limit on concurrent runs are checked before starting, and the run waits rather than start on an
overloaded host. Suite headers the runner understands are `# requires:`, `# host-requires:`, `# exclusive:`,
`# tier:` and `# testdb-mode: server`.

Rust tests. `--suites unit-tests` is how the harness's own tests run through this program. The host works
out the crates the diff affects and writes the crate list, the binaries their tests launch, any name filters
and the deny list into files under `target/`; `spira/unit-tests.sh` then builds and runs
`cargo test -p <crate>... --features integration`, which covers both the crates' unit tests and their
`tests/` targets. It runs in the container or in the sandbox, which has a read-only root, a temporary home,
no network and its own namespaces. The tests run with no release, config file or harness home declared, so a
test that depends on the fixture's installed harness fails here.

Shell suites. A repository may also keep shell suites in its suite directory, and everything said above about
scheduling, headers and per-suite result files applies to them. The harness's own tree has none.

Other tiers. `testenv ui` runs a repository's browser specs in the Playwright image pinned to the project's
version, and `testenv shots` captures screenshots, for repositories that declare them.

Record and judge. Each suite's result line is written as it finishes, timings go to the time-series files
and metrics (suites run, reds by class, slot wait, over-cap kills) to the metrics store, and the verdict line
is printed. After a batch the runner calls [`gate-diag`](../gate-diag/README.md) to write the reports. With resume configured, suites that already passed for the same inputs are
not run again.

Warm slots keep the expensive part ready. A slot is a worktree and container prepared ahead of time; a run
that takes one skips most of setup, and a refill replaces it afterwards. `warm sweep` removes slots nothing
is using.

## How it fails

| What is printed | Trigger | What clears it |
|---|---|---|
| `VERDICT FAULT rc=2 reason=usage` | Bad flags, or flags that exclude each other. | Fix the command line. |
| `reason=harness-missing` | The harness directory with `spira/testenv/Containerfile` cannot be found above the binary. | Set `SPIRA_TESTENV_HARNESS` or run from a release. |
| `reason=settings-refused` | A config key is missing or invalid, for example a relative scratch root or a zero parallelism. | Fix the key. |
| Exit 66 | The image for this tree is absent. | `testenv container image`, or wait for the image workflow to publish it. |
| `reason=build-hang` | The build stopped producing output. | Retry; inspect the build log. |
| `reason=over-cap` | The run exceeded its cap and stopped itself, or `testenv-cap` killed it. | Narrow the selection or raise the cap. |
| `VERDICT EMPTY` | Nothing was selected. | Usually correct; check the selection if not. |
| `rc=101 reason=exit-101` | The runner panicked. | Report it; the tree was not judged. |

A caller must treat exits 2 and 3 as "not judged". The gate maps them, and a missing binary, to `NO_VERDICT`.

## How it is tested

Unit tests sit beside each module and cover selection, scheduling, keys, result parsing, phases, settings
refusals and the warm-slot state machine using fake clocks, temporary directories and scripted command
results. Integration tests behind the `integration` feature (`lint_registry`, `target_reap_cli`,
`test_sandbox`, `unit_tests_script`, `watch_topics`) run the real binaries. Full container runs are exercised
by the gate and by rounds rather than by this crate's own tests.
