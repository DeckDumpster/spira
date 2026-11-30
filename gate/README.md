# gate

The certification gate judges one branch of one repository and prints a verdict. It exists so that a branch
is only ever landed on a tree that was built and tested as it will exist after landing: the gate merges the
branch onto its landing ref (the ref the branch will land on), runs the repository's own gate definition
against that merged tree, and, when the result is red, runs the landing ref alone to decide whether the red
belongs to the branch or was already there. Dwarves (worker sessions) call it on their own branch before
submitting, [`gate-worker`](../gate-worker/README.md) calls it for the landing pass, and
[`gate-run`](../gate-run/README.md) wraps it for callers with short command timeouts. It calls git, the
lifecycle store's door `spira-lc`, [`testenv`](../testenv/README.md), [`suite-select`](../suite-select/README.md),
[`spira-lint`](../spira-lint/README.md) and [`test-registry`](../test-registry/README.md). The group is
described in [Gates and tests](../docs/components/gates-and-tests.md).

## Interface

The crate builds one program, `gate`, and a library other crates link for its pure parts.

| Invocation | What it does |
|---|---|
| `gate [--home <dir>] [--release-bins] <branch> [repo-name]` | Judge the branch. `--release-bins` also builds the workspace's release binaries after a PASS. |
| `gate --definition [repo]` | Print the gate command the landing ref defines, without running it. |
| `gate wait <out>` | Wait for a detached gate whose output file is `<out>`, using `<out>.pid` and `<out>.rc`. |
| `gate fences --tree <dir> [--bin-dir <dir>]` | Print `name<TAB>command` for each fence step of the tree's definition. |
| `gate fence-run <name> --repo <root> --tip <sha> --base <ref>` | Run one fence in a throwaway worktree. Exit 0 pass, 1 fail, 2 could not run. |
| `gate fixture-config --tree <dir> [--base <rev>]` | Check that the test fixture config resolves against the tree's config registry and the landing ref's. |
| `gate status <bead>` | Print the gate's state-machine record as JSON. Exit 0 read, 1 no record, 2 usage. |
| `gate cancel <bead>` | Leave a cancel request that the running gate honours at its next state change. |

The harness directory comes from `--home`, else `SPIRA_HOME`, else `$SPIRA_RELEASE/spira`; with none the
program exits 2. `status` and `cancel` need `SPIRA_RUN`.

A judging run always ends with one line on stderr, and its exit code says the same thing:

| Verdict | Exit | Meaning |
|---|---|---|
| `PASS` | 0 | The merged tree passed, or its only reds are also red on the landing ref. |
| `FAIL` | 1 | The branch is at fault, with evidence. |
| `NO_VERDICT` | 75 | The gate could not judge (infrastructure, timeout, missing input). Nothing is known about the branch. |
| `BASE_FAIL` | 76 | The landing ref is red by itself. |

The line has the form `gate: VERDICT=<verdict> reason=<reason> branch=<b> repo=<r> suite=<s> ran=<secs>`.

Config keys it reads include `SPIRA_REPO_MAP`, `SPIRA_GATE_BUDGET`, `SPIRA_GATE_DEADLINE`,
`SPIRA_GATE_TIMEOUT`, `SPIRA_GATE_LOCK_WAIT`, `SPIRA_GATE_BUILD_STALL`, `SPIRA_GATE_UNIT_MAX_CRATES`,
`SPIRA_GATE_TARGET_CAP_MIB`, `SPIRA_GATE_TARGET_ROOT`, `SPIRA_GATE_CPU_QUOTA`, `SPIRA_GATE_LOG`,
`SPIRA_CERTIFY_PAR`, `SPIRA_VERDICTS`, `SPIRA_VERDICT_TTL`, `SPIRA_TMPFS_SHED_FREE_MIB`, and the unit and
integration test deadlines (`SPIRA_UNIT_TEST_DEADLINE_SECS`, `SPIRA_INTEGRATION_TEST_DEADLINE_SECS` and
their `_PERIODS` companions).

The gate command itself runs under an emptied environment that the gate fills in. The variables a
`gate.steps` author can rely on are `SPIRA_GATE_REPO` (the gate's worktree), `SPIRA_GATE_REPO_NAME`,
`SPIRA_GATE_BRANCH`, `SPIRA_GATE_BASE`, `SPIRA_GATE_BEAD`, `SPIRA_GATE_SELECT_HEAD`, `SPIRA_GATE_FILES` (the
changed files), `SPIRA_GATE_STEPS`, `SPIRA_GATE_BUDGET`, `SPIRA_GATE_EJECTED_SUITES`, `SPIRA_GATE_ALL`,
`SPIRA_TEST_DENY_LIST`, `SPIRA_RUN`, `SPIRA_RELEASE`, `SPIRA_TOML`, and one variable per `bin` directive.

It publishes the retained state topic `gate/<repo>/<bead>` and the chatter topic `test/<id>/red`, writes a
`gate-run` row to the time-series files, and sends `test.result` records to the log collector.

Library entry points used elsewhere: `def` (parsing `gate.steps`), `compose`, `cert` (tree certificates, read
by the landing queue), `flip` (shared with the round), `fences`, `section` (the `Gate/gate` desired-state
section), `unitrecord`, `testevents` and `real` (used by [`gate-diag`](../gate-diag/README.md)).

## State it owns

| Path | Content |
|---|---|
| `<verdicts>/<key>` | A cached PASS for one verdict key, valid for `SPIRA_VERDICT_TTL`. `<verdicts>` is `SPIRA_VERDICTS`, else `<run>/verdicts`. |
| `<verdicts>/red/<key>` | A cached red with its evidence, replayed instead of re-running. |
| `<verdicts>/fences/<repo>/<tree>` | Fences already passed for a tree. |
| `<verdicts>/base-suites/<repo>/<base-tree>/<suite>` | A suite's result on a landing-ref tree, so the base trial is not repeated. |
| `<verdicts>/trees/<repo>/<tree>` | The tree certificate: `key=value` lines recording which source (gate PASS, round GREEN, lint only) certified this exact tree. |
| `<run>/gate-machine/<id>.json`, `<id>.cancel` | The state-machine record of one gate, and a cancel request for it. |
| `<run>/gate-admission/` | Host-wide admission slots, held by lock. |
| `<run>/worktree/.gate.<repo>.<key>` | The gate's worktree, with `.lock`, `.lock.holder` and a private `.tmp`. |
| `<run>/gate.log` (or `SPIRA_GATE_LOG`) | One line per gate: time, repo, branch, wait, run time, exit code, reason, composition and per-phase timings. |

## How it works

A gate definition is the file `gate.steps` at the root of the repository, read from the landing ref, never
from the branch being judged. It has three directives and `#` comments. `step <command>` adds a shell command;
the steps run in order joined by `&&`. `bin <VAR> <package>` names a program of the workspace the steps need
and the variable that will hold its path. `own <path>` names a path that, when a branch changes it, means the
branch changes the gate itself. A repository whose landing ref has never had a `gate.steps` falls back to the
gate column of the repo map, or to the tiers declared in `.spira/testenv.toml`.

The trial proceeds through the states `queued`, `admitted`, `rebased`, `fences`, `trial` and `verdict`, each
recorded in the state-machine record.

1. Preconditions. The repo map is read, `PATH` is built from the release, and the landing ref is resolved to
   a commit once so that every later step sees the same base.
2. Merge. The branch is merged onto the landing ref in memory. A conflict is `FAIL reason=no-rebase`.
3. Cheap checks on the diff. Every changed shell file must parse, the diff must not carry bead data, must not
   bring in a foreign harness, and every commit must cite a bead that exists.
4. Definition and key. The definition is resolved and a verdict key computed: a hash of the repository, the
   merged tree, the changed files, the gate command, the harness, the bead, the ejected suites and the deny
   list. A cached PASS for the key ends the run with `PASS reason=cached`; a cached red is replayed.
5. Admission. The gate waits for one of `SPIRA_CERTIFY_PAR` host-wide slots, then locks its worktree and
   checks the merged tree out into it.
6. Composition. `compose` classifies each changed path and decides what must run. A change to Rust crates
   yields a unit composition: the touched crates and the crates that depend on them, narrowed when the count
   exceeds `SPIRA_GATE_UNIT_MAX_CRATES`. Other changes yield a suites composition, which runs the last step
   of `gate.steps`: [`suite-select`](../suite-select/README.md) picks shell suites and `testenv` runs them.
   The harness's own tree has no shell suites, so there that step selects nothing and exits 0. The gate mode
   (`suites`, `unit` or `fences`) can restrict the composition further.
7. Tools. Programs named by `bin` come from the active release unless the branch touches their sources, in
   which case they are built from the tree into `target/tree-tools/<tree id>`.
8. Run. The fences, the build and the tests run as separate phases. A unit composition builds the selected
   crates' test binaries and then runs two tiers with `cargo nextest`, one process per test, inside the test
   sandbox (`tools/test-sandbox/runner`): the unit tier is the crates' library and binary targets, and the
   integration tier is their `tests/` targets, which include the simulator's scenarios. Each tier has its own
   per-test deadline. Tests on the deny list are left out. Tool, fence and build time is not charged to the
   deadline; the test phase is capped at `SPIRA_GATE_BUDGET`.
9. Attribution. On a red, red unit tests are re-run once. A test that passes the second time is a flip: it is
   disabled in the test registry and a fix bead is filed, up to three per gate. Remaining reds trigger a base
   trial, which runs the same tests on the landing ref alone using the landing ref's definition. Red on both
   sides is inherited and does not fail the branch; red only on the merged tree is `FAIL reason=branch-red`.
10. Finish. The verdict is printed, cached, logged, published and recorded on the bead through `spira-lc`. A
    PASS writes the tree certificate; a non-PASS removes the gate worktree.

A fence is a step that checks a property of the tree without running tests. Every fence must print
`fence: <name> checked <n> <unit>` with `n` greater than zero; a fence that prints nothing or checks nothing
makes the run `NO_VERDICT reason=fence-silent`, so a fence that silently stopped matching cannot pass.

A bead ejected from a round re-enters with the suites that ejected it listed in `<run>/ejected/<bead>`; the
gate adds those suites to the composition and refuses to pass unless they were proven to run.

With `SPIRA_GATE_CPU_QUOTA` set, the gate re-executes itself inside a transient systemd scope carrying that
CPU quota.

## How it fails

A `FAIL` with no evidence attached is rewritten to `NO_VERDICT reason=no-evidence:<reason>`, so a caller
never sees an unexplained failure. The common reasons:

| Reason | Verdict | Trigger and what clears it |
|---|---|---|
| `no-rebase` | FAIL | The branch conflicts with the landing ref. Rebase the branch. |
| `syntax`, `beads-data`, `foreign-harness`, `phantom-bead-id` | FAIL | A cheap diff check refused. Fix the named file or commit. |
| `gate-definition` / `base-gate-definition` | FAIL / BASE_FAIL | `gate.steps` does not parse; the message names the line. |
| `branch-red` | FAIL | Tests are red on the merged tree and green on the landing ref. |
| `base-red` | BASE_FAIL | The landing ref is red by itself. Fix the landing ref. |
| `no-repo-map`, `release-unset`, `no-base`, `no-diff`, `config`, `deny-list` | NO_VERDICT | A required input is missing or unreadable. |
| `admission-timeout`, `lock-timeout`, `queue`, `cache-wait` | NO_VERDICT | The gate waited too long for a slot, its worktree or a shared cache. Retry. |
| `build-stall`, `timeout`, `deadline`, `phase-cap`, `budget` | NO_VERDICT | A phase ran past its limit. |
| `scratch-short`, `target-vanished`, `build-cache-fault`, `harness-fault`, `tools-unattributed` | NO_VERDICT | The build tree or tooling failed underneath the trial. |
| `fence-silent`, `reentry-unproven`, `summary-mismatch` | NO_VERDICT | A positive control is missing: something that should have reported did not. |
| `base-timeout`, `base-untestable`, `base-flake` | NO_VERDICT or PASS | The base trial could not settle attribution. |
| `cgroup-unavailable` | NO_VERDICT, exit 1 | The CPU-quota scope could not be created. |
| `cancelled` | NO_VERDICT | `gate cancel` was honoured. |
| `exit-101` | NO_VERDICT | The gate panicked. |

## How it is tested

Unit tests live beside the modules and in `src/tests`. The engine reaches the outside world only through the
`World` trait in `ports.rs`; unit tests drive it with a recording fake that scripts git answers, command exit
codes and file contents, and assert on the verdict, the reason and the sequence of calls. Two integration
tests, enabled by the `integration` feature, run against real git repositories: `tests/input_trees.rs` and
`tests/spira_scripts.rs`. The crate declares `testenv` as a test binary it needs. `real.rs`, the production implementation of `World`
(git, helper scripts, locks, the filesystem), is what those integration tests exercise. Behaviour that depends on a
real container run, on systemd scopes and on a loaded host is not covered by the unit tier.
