# Gates and tests

This group answers one question: is this tree good enough to land? It contains the certification gate that
judges a single branch, the runner that executes tests in an isolated environment, the selector that decides
which tests a change needs, the registry that records which tests are currently switched off, the catalogue
of behaviours the tests are meant to protect, and the static fences that refuse unwanted properties of the
source without running anything.

Two ideas shape all of it. First, a result must say what it knows. Every program here distinguishes "the
tree is bad" from "I could not tell", and a program that checked nothing reports that as a failure to judge,
never as a pass. Second, the judgement is made on the tree that will exist after landing: the branch merged
onto its landing ref, not the branch as its author last saw it.

## The main flow

A dwarf (worker session) has a branch for a bead (work item) and wants it certified.

1. The caller starts the gate. A dwarf can go through [`gate-run`](../../gate-run/README.md), which runs the
   gate detached and can be polled; the landing pass queues a job that the runtime task `gate.worker` picks
   up, using the [`gate-worker`](../../gate-worker/README.md) library. Both end in the same program,
   [`gate`](../../gate/README.md).
2. The gate merges the branch onto its landing ref and reads the gate definition, the file `gate.steps`,
   from the merged tree, so a branch that changes the gate is judged by the gate it would land with; the
   base trial reads the landing ref's copy. The definition lists the steps to run, the programs those steps need, and the paths
   that count as the gate's own.
3. The gate asks [`test-registry`](../../test-registry/README.md) for the deny list as of now: the tests that
   are disabled or quarantined at this instant. That text is fixed for the rest of the run.
4. The gate computes a verdict key from the merged tree, the definition, the deny list and the other inputs.
   If that exact key has already passed, the cached verdict is returned.
5. The fence steps run. The first is [`spira-lint`](../../spira-lint/README.md), which walks the tree once and
   applies every static rule, including the rule that uses [`test-plan`](../../test-plan/README.md) to refuse
   a change that removes a behaviour's last test. Each fence must report how much it checked.
6. The gate decides what to test. The harness's tests are Rust tests in two tiers: the unit tier is each
   crate's library and binary targets, and the integration tier is its `tests/` targets, which include the
   simulator's scenarios. For a change to Rust crates the gate selects the touched crates and the crates that
   depend on them, builds their test binaries, and runs both tiers with one process per test inside the test
   sandbox, leaving out tests on the deny list.
7. A repository may also keep shell suites, scripts that declare in header comments which files they cover.
   For those the last step of `gate.steps` calls [`suite-select`](../../suite-select/README.md) to map the
   diff to suites and fit them to the time budget, and [`testenv`](../../testenv/README.md) to build the tree,
   bring up the fixture container and run them. The harness's own tree has no such suites, so this step
   selects nothing there. `testenv` is also how a dwarf runs the Rust tests of its diff before submitting
   (`testenv --suites unit-tests`).
8. On a red result the gate re-runs red unit tests once. A test that then passes is a flip; the gate records
   it in the registry as disabled and files a bead to fix it. For what remains red, the gate runs a base
   trial: the landing ref's own fences, on the landing ref alone. A fence or suite that is red there too is
   inherited and does not fail the branch; a unit-test red is charged to the branch.
9. The gate prints `PASS`, `FAIL`, `NO_VERDICT` or `BASE_FAIL`, records the verdict on the bead, and on a
   pass writes a tree certificate that the landing queue requires.

The same pieces serve the round, the batch run that certifies several beads together before they land. Where
a gate tests the crates a change touches, a round builds the whole workspace and runs both tiers over all of
it: the unit tier, then the integration tier, each defined once in `spira-config` so the gate and the round
use the same cargo invocation. A round also runs the fences, runs any shell suites through `testenv`, applies
the same deny list, uses the same flip handling from the `gate` library, and writes the same kind of tree
certificate.

Continuous integration uses them a third way. The workflow builds `suite-select` to choose suites for a pull
request, runs `testenv` for them, runs selected `spira-lint` rules, and then runs
[`gate-diag`](../../gate-diag/README.md) to turn the results into reports and annotations. Later,
[`gate-check`](../../gate-check/README.md) reads those annotations and files beads for suites that flake and
for a main branch that stays red. A separate workflow builds and publishes the `testenv` container image
whenever its inputs change, so runs find it ready.

## Members

| Crate | What it is | Document |
|---|---|---|
| `gate` | Judges one branch merged onto its landing ref and prints a verdict. | [gate](../../gate/README.md) |
| `gate-run` | Runs the gate detached so callers with short timeouts can poll for the verdict. | [gate-run](../../gate-run/README.md) |
| `gate-worker` | The logic that drains the landing pass's queue of gate jobs, run by the task `gate.worker`. | [gate-worker](../../gate-worker/README.md) |
| `gate-diag` | Turns a finished batch's result files into JSON, JUnit and a printed diagnosis. | [gate-diag](../../gate-diag/README.md) |
| `gate-check` | Watches the workflow runs that beads wait on, and files beads for flaky suites and a red main branch. | [gate-check](../../gate-check/README.md) |
| `testenv` | Builds a tree, runs tests in an isolated container or sandbox, and reports one verdict. | [testenv](../../testenv/README.md) |
| `suite-select` | Maps a diff to the suites that cover it and fits them to a time budget. | [suite-select](../../suite-select/README.md) |
| `test-registry` | Records which tests are disabled or quarantined, why and until when, and issues test ids. | [test-registry](../../test-registry/README.md) |
| `test-plan` | Defines and validates the catalogue of use cases and derives the coverage matrix. | [test-plan](../../test-plan/README.md) |
| `spira-lint` | Runs every static fence over one walk of the tree. | [spira-lint](../../spira-lint/README.md) |

## Shared vocabulary

| Term | Meaning |
|---|---|
| Landing ref | The ref a branch will be landed on. Everything is judged merged onto it. |
| Verdict | `PASS`, `FAIL`, `NO_VERDICT` (could not judge) or `BASE_FAIL` (the landing ref itself is red). |
| Fence | A check of the tree that runs no tests. It must report a non-zero count of things checked. |
| Unit tier | The tests in a crate's library and binary targets. |
| Integration tier | The tests in a crate's `tests/` targets, enabled by the `integration` feature. |
| Suite | A shell test script, `test-*.sh`, with header comments stating what it covers. The harness has none; other repositories may. |
| Use-case tier | `T0` to `T4`: the cheapest kind of test that would catch a regression in a use case. |
| Covers | The header line by which a shell suite claims files, shell functions or use cases. |
| Deny list | The tests switched off at an instant: disabled ones do not run, quarantined ones cannot fail a run. |
| Flip | A test that fails and then passes on the same tree. It is disabled and a fix bead is filed. |
| Use case | A stated behaviour with an id, `UC-<area>-NN`, that tests are measured against. |
| Tree certificate | A record that a named source certified one exact tree. |

## Exit-code conventions

The programs agree on a small set of codes so that a caller can tell a bad tree from a failed tool.

| Code | Meaning | Used by |
|---|---|---|
| 0 | Good, or done. | all |
| 1 | The thing judged is bad: a failing branch, a red run, a finding, an unclaimed file. | `gate`, `testenv`, `spira-lint`, `suite-select` |
| 2, 3 | Usage error or the tool itself failed. | `testenv`, `spira-lint`, `test-registry` |
| 4 | For `spira-lint`, the tree could not be walked and nothing was linted. For `testenv`, the workspace under test does not build, which is the tree's fault. | `spira-lint`, `testenv` |
| 5 | Suites were selected and every one was skipped; nothing was tested. An empty selection is green. | `testenv` |
| 75 | Could not judge. | `gate`, `suite-select`, steps in `gate.steps` |
| 76 | The landing ref is red. | `gate` |

A step in `gate.steps` that meets a tool failure must exit 75, not 1, so that the gate does not blame the
branch. The suites step maps the runner's fault codes and a missing binary to 75 for this reason.

## Contracts with other groups

What this group needs:

- From [Configuration and releases](configuration-and-releases.md): resolved config keys, the repo map that
  names each repository's landing ref, and the active release from which tools are run. A gate uses released
  tools unless the branch changes their sources.
- From [Stores](stores.md) and [Lifecycle](lifecycle.md): the door `spira-lc`, through which the gate checks
  that commits cite real beads, records a verdict on a bead, and reads whether a bead has landed.
- From [Foundations](foundations.md): the time-series files that hold suite timings, the metrics and log
  clients, and the bounded subprocess helpers.
- From [Messaging and law](messaging-and-law.md): the broker on which gate state and red tests are published.

What this group offers:

- To [Rounds and landing](rounds-and-landing.md): the verdict the landing pass waits for, filed by
  `gate-worker`; the tree certificate the landing queue requires; the `testenv` runner; the deny list; and the
  flip handling the round shares.
- To [Dwarves and work](dwarves-and-work.md): `gate-run` as the way a dwarf certifies its branch, and
  `testenv` for running tests before that.
- To [Runtime tasks](runtime-tasks.md): the `gate-check` engine, run as the task `gate.check`; the
  `gate-worker` library, run as `gate.worker`; and the `testenv` cap check, run as `watch.testenv_cap`.
- To [Detection and repair](detection-and-repair.md): the topics `gate/<repo>/<bead>` and `test/<id>/red`,
  the `testenv-cap` reports, and the `ci.failed` event.
- To [Scripts, units and workflows](scripts-units-and-workflows.md): the programs the gate and image
  workflows call, and the `gate.steps` format.
- To every crate: the rules in `spira-lint`, which apply to all source in the repository, and the requirement
  that each Rust test carries a test id.
