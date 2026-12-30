# testenv

`testenv` is the test runner. Given a branch of a repository, it builds the tree, brings up an isolated
environment, runs the selected tests in it, and reports one verdict. It exists so that every test run, whether
a dwarf's own check, a gate or a round, happens against the same fixture: a container holding an installed
copy of the harness with no network and no access to the operator's live state. The
[`gate`](../gate/README.md) calls it for the test phase, rounds call it for a whole batch, and people call it
by hand. It calls git, cargo, podman, bubblewrap
and [`test-registry`](../test-registry/README.md) (through the deny list). See
[Gates and tests](../docs/components/gates-and-tests.md).

## Interface

The crate builds four programs and a library.

### `testenv`

The default invocation is a run:

```
testenv [--mode parallel|serial] [--suites <list|->] [--profile <p>] [--direct]
        [--artifacts <dir>] [--deadline <secs>] [--repeat-reason <why>] [--tests ...] [--crates ...]
        [--runner container|sandbox] [--nested-containers <names>] [--record <path>]
        [--share-keep <key> | --share <key> | --share-publish <key>] [--report [N]] [--bare-tip]
        <branch> [<repo-name>]
```

| Flag | Effect |
|---|---|
| `<branch>` | Any revision git can resolve: a branch, `HEAD`, a commit id. |
| `<repo-name>` | A name in the repo map, or a path (it contains `/`). Absent, the repository `SPIRA_REPO` names, else the tree the running binary sits in. A name the repo map does not hold is `reason=repo`. |
| `--suites` | What to run. `unit-tests` runs the Rust tests of the crates the diff affects; this is the form the harness itself uses. Otherwise a comma-separated list of shell suites (`test-*.sh` in the repository's suite directory), or `-` to read the list from stdin, one name per line. A name that does not exist is `reason=unknown-suite`; an empty stdin is nothing to run and exits 0. The flag may be given once. |
| (no `--suites`) | A repository that declares its own tiers runs its default tiers; `--tests` selects `unit-tests` alone; any other run selects nothing, says so and is green. |
| `--mode` | Run suites in parallel (the default) or one at a time. The mode is recorded in every result and is part of the key. |
| `--profile` | The cargo profile to build. The default is `dev`. |
| `--artifacts <dir>` | Test prebuilt executables from a directory and run no cargo at all. The directory must hold an executable for every binary target of the workspace under test, and at least `spira-config`, `test-plan` and `testenv`. Excludes `--profile`. |
| `--deadline <secs>` | A hard bound on the whole run, counted from process start. It also selects the warm path. See "The deadline" below. |
| `--tests`, `--crates` | Narrow a unit run to tests whose names contain one of the given names, or to exactly the named workspace crates. `--tests` without `--suites` selects `unit-tests` alone. `--crates` excludes `--direct`. |
| `--direct` | Select the touched crates and their direct dependents only, not every transitive dependent. |
| `--runner` | Where unit tests run: the container, or a sandbox on the host (bubblewrap, or Seatbelt on a Mac). Outranks `SPIRA_TESTENV_UNIT_RUNNER`. |
| `--record <path>` | Write a unit-run record that other tools read to show which checks ran. |
| `--repeat-reason <why>` | Run again although a verdict for this key is cached: a cached green is re-run, and a cached red is re-run when the reason is at least ten characters. |
| `--share-keep`, `--share`, `--share-publish` | For a repository that declares its own tiers: successive calls take turns in one checkout and one build cache. `--share-keep` leaves the share for the next call, `--share` is the last call and publishes it to the repository's warm cache, and `--share-publish` runs no tier, only publishes a kept share, prints no verdict and exits 0. The three are mutually exclusive. |
| `--report [N]` | Print each suite's median duration over its last N timing rows (default 20) as JSON and exit. Needs no branch. |
| `--bare-tip` | Test the branch tip as it is, without merging it onto its landing ref. |

`--mode`, `--suites`, `--profile`, `--artifacts`, `--tests`, `--crates`, `--deadline` and `--report` also
accept the `--flag=value` spelling, and `--` ends the options.

Other verbs:

| Verb | What it does |
|---|---|
| `test-bins <package>...` | Print the test binaries the named packages need. |
| `lint [--verify] <tip> [<repo>]` | Run the tiers a repository lists under `lint` in its declaration against that exact tip and record a pass for it. A repository that declares none records `none`; a declaration Git cannot read is a fault, never an absent one. `--verify` only reads the record. Exit 1 red, 2 fault; a fault records nothing. |
| `owed <tip> <repo>` | Say which declared tiers a tip's diff obliges it to have passed, from each tier's `paths`. |
| `preflight --suites <list> [--dir <d>]` | Check that the host has what the suites' `# host-requires:` headers name. Exit 1 missing, 2 usage. |
| `session-reap (--bead <id> \| --unit <name>) [--ending [<holder>]]` | Remove one builder session's containers. See "A session's containers" below. Exit 1 when it fell short, 2 usage. |
| `status [--json] <results-dir>` | Print the state of a run, its suites and its verdict, from its event file and nothing else. |
| `container up\|down\|exec\|probe\|tag\|image\|publish\|prune` | Manage the fixture container and its image. See "The container driver" below. |
| `testdb ...` | Manage throwaway test databases. See "Test databases" below. |
| `warm refill <slot>`, `warm sweep` | Prepare or reclaim warm slots. |
| `shots ...`, `ui <repo> [spec...]` | Screenshot and browser test tiers of a repository that declares them. |
| `wait <out>` | Wait for a detached run. |
| `plan <json>` | Internal: runs inside the container to perform setup in one call. |

The last line a run prints on stdout is its verdict:

| Line | Exit | Meaning |
|---|---|---|
| `VERDICT GREEN ...` | 0 | Every selected test passed. |
| `VERDICT RED ...` | 1 | At least one test failed. |
| `VERDICT FAULT rc=2 ... reason=<r>` | 2 | The runner or the caller failed before or while testing; nothing is known about the tree. |
| `VERDICT FAULT rc=3 ... reason=<r>` | 3 | Setup inside the container failed, or the build tool is missing or broke for a reason that is not the tree's. |
| `VERDICT FAULT rc=4 ... reason=build` | 4 | The workspace under test does not build. This one is the tree's fault. |
| `VERDICT EMPTY rc=5 ...` | 5 | Suites were selected and every one was skipped, so nothing was tested. |

A selection that is empty to begin with is the opposite case and is green: `VERDICT GREEN ran=0 selected=0`,
exit 0. `ran=` counts suites that executed. Where they apply the line also carries `cached=<when>`,
`deferred=<n> (deadline <S>s)`, `skipped=<n>`, `tests=<names>` for a run held to `--tests`,
`slot_wait=<n>s suite=<n>s` (time queued for admission, and the run itself), `first=<suite>: <case>` on a
red whose suite named its first failing case, and `session=main|sim` on a setup fault. While it runs, a run
prints one line per suite as it completes.

Registered config keys are read from the config file, not the environment, and a key the file does not
resolve refuses the run. The main ones: `SPIRA_TESTENV_SCRATCH_ROOT` (required, absolute; also holds each image build's context, log and buildah `TMPDIR`),
`SPIRA_BATCH_MAXPAR`, `SPIRA_BATCH_MAXPAR_CEILING`, `SPIRA_BATCH_MEM_RESERVE_MIB`,
`SPIRA_BATCH_MEM_PER_SUITE_MIB`, `SPIRA_BATCH_ORPHAN_MIN_AGE`,
`SPIRA_SUITE_TIMEOUT`, `SPIRA_TESTENV_SUITE_CAP`, `SPIRA_TESTENV_GATE_CAP`,
`SPIRA_TESTENV_SLOT_WAIT`, `SPIRA_TESTENV_RUN_SCOPE`, `SPIRA_TESTENV_MAX_RUNS`,
`SPIRA_TESTENV_MAX_CONCURRENT`, `SPIRA_TESTENV_QUEUE_TIMEOUT`, `SPIRA_TESTENV_QUEUE_POLL`,
`SPIRA_TESTENV_TARGET_CAP_MIB`, `SPIRA_TESTENV_UNIT_RUNNER`, `SPIRA_TESTENV_BUILD_HANG_SECS`,
`SPIRA_TESTENV_PIDS_LIMIT`, `SPIRA_TESTENV_REGISTRY`, `SPIRA_VERDICT_TTL`, `SPIRA_RESULTS_KEEP_DAYS` and
`SPIRA_RESULTS_PRUNE_MAX`.

Other names are read from the environment of the one invocation, each with a built-in default:
`SPIRA_TESTENV_HARNESS` (where the harness tree is), `SPIRA_TEST_DENY_LIST` (the deny-list file the run is
handed), `SPIRA_TESTENV_SCRATCH_SLOTS` (4), `SPIRA_TESTENV_WARM_SLOTS` (3), `SPIRA_TESTENV_SETUP_SHARE` (50,
clamped to 10..90), `SPIRA_TESTENV_WARM_BOOT_TIMEOUT` (600), `SPIRA_TESTENV_RESUME`,
`SPIRA_VERDICT_REPEAT_CONSIDERED` (the environment form of `--repeat-reason`, which lifts a refused red
only), `SPIRA_BATCH_RESULTS` and `SPIRA_VERDICTS` (where results and verdict files go),
`SPIRA_BATCH_SUITE_DIR`, `SPIRA_BATCH_INSTANCE`, `SPIRA_BATCH_SKIP_INSTALL`,
`SPIRA_BATCH_EXEC_FAULT_THRESHOLD` (5), `SPIRA_WORK_BEAD_ID` (marks a run as a dwarf's) and
`SPIRA_TESTENV_TIER_EVENTS`.

### A repository with a check policy

When the operator has registered a check policy for the repository (`spira-config repo policy`), a run with no
`--suites` runs the registered gate checks, and `--suites` takes their names; the tree's `.spira/testenv.toml`
tiers are not run, and a tree needs none. Pass the registered name as `<repo-name>` so the policy is found.
Each fixture is checked against its registered digest before any check starts, and a check's own fixtures again just before its container does (a mismatch or an unreadable
fixture is `VERDICT FAULT rc=2 reason=fixture`, naming it and both digests); a matching fixture is mounted
read-only, only into the checks that name it, at `/run/spira-fixtures/<name>`, and the check is told the path
in `SPIRA_FIXTURE_<NAME>`. The window between that last check and the mount is the host's: a process that writes the path in it is the operator's to keep out. A policy that cannot be read is `reason=policy`; the tree's declaration is never run
in its place. The tree's `lint` tiers and `owed` stay as extra checks before a submit and never stand in for a
registered check. A check whose `argv` runs a script from the candidate's tree leaves that script in the
candidate's hands.

Under a policy's `isolation = "offline"`, each check's container has no network, every capability dropped and
no-new-privileges, and mounts exactly two kinds of thing: a fresh checkout of the commit under test, holding
that commit alone, removed after the check; and private copies of its fixtures, read-only. The checkout and
the copies are open to every identity, so the image's default user can use them whatever the host's umask and
the runtime's user mapping; the run's directory is closed to the host's other users. Before the check starts,
a container with the same mounts and confinement proves that access with `sh`, which the image must therefore
hold; a refusal, or an image without it, is `VERDICT FAULT rc=2 reason=checkout`. No warm cache, share, deny
list or overlay is mounted. Before any check starts the runtime must prove itself rootless and hold every image
already, or the run is `VERDICT FAULT rc=2 reason=container-backend` and nothing is pulled.

### The over-cap backstop

With `SPIRA_TESTENV_RUN_SCOPE` on, a run re-execs into its own transient systemd scope (`spira-testenv-<pid>`)
whose `RuntimeMaxSec` the run keeps equal to its cap: the flat bound (cap, the slot wait
and a grace) when the scope starts, then cap left plus grace at arming and at the last release of an admission
or compile hold, and `infinity` while one is held. At the limit systemd stops the whole scope, so the run and
every descendant die together; no watcher finds the run. The scope carries the caller's own `cpu.max` and
`memory.max`. A run that cuts itself off sets the limit one second ahead before it exits.

### `target-reap`

`target-reap [--dry-run] [--if-below-floor] [--worktrees <dir>] [--fraction <f> [--scratch]]` removes the
build directory of worktrees whose bead has landed, skipping any in use and keeping any whose state it
cannot read. `--fraction` limits a pass to the oldest share of the idle build directories. Exit 0 for a
completed pass, even one that removed nothing; 1 when a removal failed or free space could not be read; 2 for
usage or a config value that does not resolve.

### `bd-meter`

`bd-meter --install <home>` links shims that record how long each store command takes into the file named by
`SPIRA_BD_LOG`.

## A session's containers

`session-reap` takes the containers `testenv` recorded for the session (`<run>/session-containers`) and every
other container, running or stopped, that is the session's, so one started by hand goes too. It asks the selected
backend and judges each container as it removes it. A container names a bead by a whole path segment under
`<run>/worktree/`, the bead's worktree or its gate tree, in its mounts, working directory, create command,
labels, command or entrypoint; the leftover check reads the same fields through the same code.

- A container that names the gate tree, or that `testenv` started and recorded for no session, is a gate's or
  round's own: it is left while one of that bead is live.
- A container that also names another bead is left while that bead has a live session, gate run or round.
- A live session's containers are left. `--unit`, and `--bead` with `--ending <holder>`, are a session's own end:
  that session is not live, a manual hold on its bead keeps nothing, and when a later one of the bead is, a container created before it began is still
  taken. Without them, a live session keeps everything.
- The harness's fixture and warm containers are left.
- A dwarf records its unit's bead in `<run>/session-units/<unit>`, which outlives its pidfile; `--unit` reads it
  and then removes it.

Each is printed as `removed <name>`, `failed <name>` or `left <name>: <reason>`; a listing that fails is printed
as `unlisted <error>`. Exit 1 for a container that would not go, one whose owner cannot be told, or a failed
listing. A container naming no worktree or gate tree belongs to no session.

## State it owns

| Path | Content |
|---|---|
| Results directory of a run, `<run>/batch-results/<key>` | Per suite: `<suite>.result`, one line `<status> <epoch> <secs> <fingerprint> <mode> <producer> <rc>`; `<suite>.out`, its output; `<suite>.tap.json`, a summary of its test-protocol lines. The result file is written last, so its presence means the suite completed. Also `run.events` (the state log), `batch.meta` and `runner.meta` (`key=value` facts about the run and the host), `timing.tsv`, `results.jsonl` (one row per suite or case) and, after a setup fault, `fixture-fault.out`. A repository's own tier leaves `<tier>.log`. |
| `<run>/verdicts/batch-<key>` | The cached verdict for a key: `key=value` lines with `verdict=green\|red\|partial`, when it was recorded and, for a red, the red suites. |
| `<scratch>/.testenv-slot-<i>` | A scratch slot: a reused detached worktree with a `.lock` beside it. `SPIRA_TESTENV_SCRATCH_SLOTS` of them. |
| `<scratch>/.testenv-warm-<i>` | A warm slot: a prepared worktree with a `.lock` and a `.spare` record naming the container booted on it. |
| `<scratch>/image-build-<pid>-<time>` | A cold image build's context, log and buildah `TMPDIR`. Its `build.lock` is held while any process of the build lives, and on podman every working container it makes records the stage. Once the lock is free the stage and those containers are removed: by the build when it ends, by the detached reaper it starts (`testenv container reap`) when testenv is killed, and by the next cold build for whatever both missed. A container that will not go keeps its stage. |
| `<scratch>/image-reclaim.log` | What the reapers said, restarted once it passes 64 KiB. |
| `<tmp>/<container>.owner` | The pid that owns a container. One live run per key. |
| `<run>/testdb-templates/template-<key>` | Test-database templates kept across runs, at most four. |
| `<run>/lint-pass/<tip>` | A record that the lint tiers passed for a tip. |
| `<run>/testenv-evidence/<repo>-<tier>.tail` | The last lines of a red tier of a repository's own. |
| `<run>/testenv-warm.log` | Log of warm-slot refills and sweeps. |
| Time-series files | `suite-timing` rows, one per executed suite plus one for the whole run, and `round` rows. |
| Containers and volumes | Containers labelled `spira.testenv=1`, named `spira-batch-<instance>` for a run and `spira-warm-<i>-...` for a spare; images `localhost/spira-testenv:<tag>`; and unit build volumes `spira-unit-cargo-target-<branch key>`. |

Suite statuses in a result line are `ok`, `skip`, `red`, `timeout`, `quarantined-red`, `disabled`, `skip-req`,
`unreached`, `deferred` and `fault`. `unreached` marks a selected suite that has no result because the
runner failed, and `deferred` one that the deadline cut or never let start. A suite that skips itself
(exit 77) or whose `# requires:` token is missing in the container is recorded as `red`, or
`quarantined-red` on a quarantined suite, with the requirement kept in the fingerprint: a skip is never a
pass. A cut suite gets no timing row, so a truncated duration never lowers its measured cost.

## How it works

A run is a pipeline: resolve, acquire a worktree, select, key, check the cache, build, bring the container
up, install, run, record, judge, tear down. Its progress is appended to `run.events`, which `testenv status`
reads.

Four properties hold throughout. The binaries under test are the ones cargo built from the tree under test
and nothing else. The build path is stable, so cargo's incremental state survives between runs. A selected
suite with no result is never counted as passed. And the verdict is stated on the last line, never inferred
by a caller from the absence of failures.

Admission. Every run takes a slot in the run pool, sized by `SPIRA_TESTENV_MAX_RUNS`. A run past the ceiling prints
`testenv: waiting for a CPU slot (<n> running)` and waits; it is never refused. A run started by a gate
under the gate's own slot token takes none. Later the run takes a slot in the unit pool when the unit tier
is selected, and one in the test pool for the time it holds a container.

Resolve and worktree. The branch is resolved in the named repository and, unless `--bare-tip` is given,
merged onto its landing ref so that the test sees the tree as it will land. The run then picks where to
build, in this order:

1. With `--deadline`, no `--artifacts` and `SPIRA_TESTENV_WARM_SLOTS` above zero, a free warm slot.
2. The caller's own worktree, when the current directory is inside a worktree of the repository, or the
   branch is checked out in one, and that worktree's `HEAD` is exactly the commit under test and it has no
   uncommitted change. The build and the test then happen in place, and the worktree is never removed.
3. A free scratch slot, taken under an exclusive lock. The slot is checked out to the commit and cleaned of
   everything except `target/`, so cargo's build state stays warm across runs.
4. A throwaway worktree, removed when the run ends. Slots are never waited for.

Nothing is written into the worktree except under `target/`.

Select and key. The suite list is filtered through the deny list the run is handed in
`SPIRA_TEST_DENY_LIST`, which is the only source of a test's lifecycle state: a disabled suite is not run,
and a quarantined one runs but cannot turn the verdict red. A batch key is then computed from the
repository, the tree, the image tag, the selection, the harness, the mode, the producer and the profile.
The harness part is a hash of the running `testenv` executable.
With `--artifacts` the key also carries a hash of the prebuilt executables' names and contents, so a
prebuilt green never answers for another build of the same tree. With `--tests` it carries the names. When
the unit tier is selected it carries the merge base with the landing ref and the list of selected crates,
because one tree selects different crates over different bases.

The verdict cache is consulted before anything is built. A green verdict recorded for the same key within
`SPIRA_VERDICT_TTL` is returned as `cached`, after printing each suite's recorded line; a hit with a missing
result record is treated as a miss. A red recorded for the key refuses the run with `reason=repeat-refused`,
because running the same inputs again cannot change the answer; a reason of at least ten characters lifts
it and is recorded with the new verdict. A partial result, a green whose suites were cut by the deadline,
is recorded and is never a cache hit. A unit tier that selected no crate tested nothing, so that run's
verdict is neither read from nor written to the cache; and an empty crate list is believed only for a diff
that has commits and touches no Rust source or manifest, otherwise the run ends `reason=unit-no-crates`.

Build. The workspace is built in the worktree with `cargo build --profile <p> --workspace`, through the
host's compilation cache and without incremental compilation. With `--artifacts` nothing is built: the
directory is validated before anything else and its executables are copied to `target/prebuilt/`, which is
emptied first. A filtered unit run (`--tests` with only the unit tier) builds no workspace on the host, stages
no binary and installs nothing; the unit script builds the crates that hold the named tests. A build still
running after `SPIRA_TESTENV_BUILD_HANG_SECS` is stopped with `reason=build-hang`.

The deadline. `--deadline S` is a budget for the whole run, and a setup that cannot finish in its share of
it is a named fault, never a silent overrun. Setup, meaning the image tag, the container, the install, the
requirement checks and the test databases, must finish within `SPIRA_TESTENV_SETUP_SHARE` percent of `S`; a
phase still running then is killed and the run ends `reason=deadline-<phase>`. A container slot may wait for
at most half of what is left of setup, after which the run ends `reason=queue`. At `S` no further suite
starts and running suites are killed; both are recorded `deferred`, a status distinct from `timeout` (the
suite's own fault) and `unreached` (the runner's). A run cut this way is red only if a suite that finished
is red, and otherwise green with `deferred=<n>`; but a run in which no suite finished judged nothing and
ends `reason=deadline-suites`. The host build is not metered: it and the waits for a unit or test slot move
both instants later, and only the build-hang guard bounds a compile. The wait for the run slot is the
exception; it counts, and it ends the run with `reason=deadline-slot`.

The cap. Independently of the deadline, every run carries a wall-clock cap from config: the suite cap for
a run without `--deadline`, and the larger of the gate cap and the deadline, plus 30 seconds, for one with
it. The cap's clock stands still while the run waits for admission or compiles. At the cap the run cancels
itself through its signal path, kills its containers, and ends `reason=over-cap`, naming each suite or
phase that was still running and quoting the last 60 log lines of the four longest-running ones. A run that
has not unwound 30 seconds later removes its containers and exits, leaving its scope a second to stop the rest. A dwarf's run (one with
`SPIRA_WORK_BEAD_ID` set) may not pass a `--deadline` above the suite cap. The backstop is the
run's scope (see the over-cap backstop below).

Environment. The fixture container runs as an unprivileged user on an isolated network with no route out,
with the worktree mounted at `/workspace`. Its image is built from `spira/testenv/Containerfile` and tagged
with a hash of everything that goes into it, so an unchanged build closure reuses the image. A run never
builds the image: it starts the container with `--no-build`, and an absent image ends the run
`reason=image-not-ready`. Before the container starts the run claims its owner file; a second run with the
same key finds it claimed by a live pid and ends `reason=concurrent-run` instead of sharing the container.

Setup inside the container is one `podman exec`, because every exec queues on podman's global locks and the
toll under load is paid per call. The host links its own executable into the worktree at
`target/.testenv-runner/testenv` and runs `testenv plan <json>` there as the suite user. The plan lists the
steps with their arguments, environment, phase and whether each must succeed; the runner executes them in
order and frames each result. The steps are:

1. Stage the tree under test as a release at `/tmp/spira-release-<instance>`: the tree's top-level entries
   linked in, and a `bin/` holding one link per binary target of the workspace. Every later command that
   runs harness code gets `SPIRA_RELEASE` set to that directory and a `PATH` set outright to its `bin/` and
   `spira/` followed by the image's own path, as a production launcher does. A binary the build did not
   produce is `reason=stage`; `bin/` is never partial.
2. Configure an instance, which writes the config file every suite is handed.
3. Only when the unit tier or a suite declaring `# requires: testenv` is selected: suspend the units that
   cannot run in the container, then install the instance's units.
4. Check each distinct `# requires:` token once.
5. Build the test-database template.

A failed must-succeed step is a fault with exit 3 (`reason=stage` or `reason=install`); a requirement that
is not met is not a fault; a plan that returns fewer results than steps is a fault, never a pass. The plan
is always run by the host's `testenv`, never the tree's, so both ends speak one format whatever is under
test.

A repository other than the harness has no `spira/` directory and declares its tiers in
`.spira/testenv.toml`; see "Repositories that declare their own tiers" below. A tree with neither ends
`reason=no-test-entry`.

Run. Suites are scheduled up to a parallel width at a time: suites marked `# exclusive:` first and alone,
then the rest in the order given. The caller states how many suites run at once, as `TESTENV_SUITES_AT_ONCE`, and how many cargo
jobs, as `CARGO_BUILD_JOBS`; testenv reads nothing of the machine to choose either, and refuses by name without
them. A builder is handed both by the host's `sweep.pool` task. Each suite is
bounded by `SPIRA_SUITE_TIMEOUT`. Before each launch the scheduler checks that the container is still alive. In parallel mode each suite gets
a private home and run directory inside the container.

Suite headers the runner understands, read above the suite's first `set -` line, are `# requires:`,
`# host-requires:`, `# exclusive:`, `# tier:`, `# pids:` (the processes the suite holds at peak, counted
against the container's process budget), and `# testdb-mode: server` or `embedded`. The host
requirements of every suite about to run are checked before any container starts.

Three failures of the runner must never read as a red suite: the container dying mid-run, a run of suites
that fail in zero seconds with no output (the exec is not reaching them), and the suite user's account
vanishing from the container. On any of them the affected results are rewritten `unreached` and the run is
a fault. A suite whose exit status podman lost is re-run once, and a run that still cannot vouch for every
suite ends `reason=exec-lost`.

Teardown always runs, including on a signal. The container is renamed, so the name is free for the next
run of the same key at once, and removed by a detached process the run does not wait for; a removal that
fails leaves an ownerless container that the orphan sweep takes. The sweep itself never runs on a run's
critical path: it is spawned detached as `testenv warm sweep`, one at a time, or done by a warm slot's
refill. It removes containers whose owner file names a dead pid, and ownerless ones older than
`SPIRA_BATCH_ORPHAN_MIN_AGE`.

Rust tests. `--suites unit-tests` is how the harness's own tests run through this program. The host works
out the crates the diff affects and writes the crate list, the binaries their tests launch, any name filters
and the deny list into files under `target/`; `spira/unit-tests.sh` then builds and runs the tests, with
`--features integration`, both the crates' unit tests and their `tests/` targets. It runs in the container
or in the sandbox, which has a read-only root, a temporary home, no network and its own namespaces. The
tests run with no release, config file or declared harness home, so a test that depends on the fixture's
installed harness fails here.

Either runner gives each test what a round gives it: the gate's two nextest tiers, one process per test,
under the `SPIRA_UNIT_TEST_DEADLINE_*` and `SPIRA_INTEGRATION_TEST_DEADLINE_*` per-test deadlines, with no
doctests. A sandbox or container that cannot start nextest ends `reason=unit-no-nextest`.

The sandbox is used only when the unit tier is the whole selection and the runner setting or `--runner` asks
for it. A test that needs a container backend carries `#[ignore = "needs nested containers"]` and nothing
else: no other runner counts it as a pass, and no list names it. `#[test_id]` lists it under a
`needs_nested_containers` module, which is how a run recognises it, and refuses a near-miss reason at compile
time. A run whose `--tests` names one, and would otherwise be green, is run again with
`--nested-containers <names>` (the round passes it and starts there): in a container with nested containers,
whatever the runner setting. There the tests run one at a time, outside the test sandbox, with
`SPIRA_VM_CONTAINER_TEST` set, a vfs inner podman and the metrics images pulled; if that setup fails the run
is `reason=nested-containers`. Every other run leaves them out and names those its selection skipped in a
`NOT RUN` line and as `not_run=<names>` on the verdict line. In the container
each unit run mounts its branch's own cargo target volume, or its tree's for a revision that is no local
branch, so runs alternating between branches never clean each other's builds; the volumes together are
swept to `SPIRA_TESTENV_TARGET_CAP_MIB`, least recently written first. Each name given to `--tests` must
run at least one test, counted from the test output, or the run ends `reason=tests-matched-none`; a
filtered run is never resumed and leaves no timing row. With `--tests` and a diff that touches no crate,
the crates are every workspace member whose sources hold one of the names.

Shell suites. A repository may also keep shell suites in its suite directory and name them to `--suites`, and
everything said above about scheduling, headers and per-suite result files applies to them. The harness's own
tree has none.

Other tiers. `testenv ui` runs a repository's browser specs in the Playwright image pinned to the project's
version, and `testenv shots` captures screenshots, for repositories that declare them. Screenshots are
evidence for review and gate nothing.

`testenv shots <repo> <path>... [--widths 390,1440x813] [--themes light,dark]` captures every page at
every viewport, once per theme, in one run. A `--widths` entry `W` is 900 high and writes
`<slug>-W.png`; `WxH` writes `<slug>-WxH.png`. With `--themes` each name gains `-<theme>`, and the
theme (lowercase letters, digits, `-`) is stored before the page loads under the `localStorage` key
`[shots] theme_key` names; a repository that declares none is refused. Each run replaces the tip's
images.

### Repositories that declare their own tiers

A registered repository whose tree has no `spira/` directory is tested through the file
`.spira/testenv.toml` in the tree under test. Unknown fields are rejected.

| Key | Meaning |
|---|---|
| `image` | The container image the tiers run in. |
| `workdir` | Where the tree is mounted in the container. |
| `timeout`, `cap` | A per-tier bound, and the bound on the whole check when the caller gives no `--deadline`. |
| `default` | The tiers run when `--suites` is absent. Absent, all of them. |
| `lint` | The tiers that are the fast compile-and-lint check `testenv lint` runs. |
| `ci_entry`, `runtime`, `build_tools` | Read by other programs: the full check a round runs, and the declared language runtime. |
| `[tier.<name>]` | `argv`, `env`, an optional `timeout`, an optional `image` for that tier only, `paths`, the paths whose change obliges a passing run of the tier (`testenv owed`), and `needs`, what the tier needs that its image lacks (`podman`, `systemd`, `git`, `docker-rootless`). |
| `[ui]`, `[shots]` | How to run browser specs and capture screenshots. `[shots]`: `argv`, `image`, `timeout`, `widths`, and `theme_key`, the `localStorage` key the pages keep their theme in. |

A tier with `needs` is run on a round VM (`round-vm run --ci-entry`), never in a container on the spira host. Before it starts, each need is checked against the host: one it cannot give ends the run `VERDICT FAULT rc=2 reason=tier-needs`, with a line naming the need and how to get past it; a tier that ran and failed is still red. The VM's own failure is `reason=tier-host`. A tier needing `docker-rootless` is given `SPIRA_CONTAINER_BACKEND=docker` and `SPIRA_DOCKER_HOST` naming the round image's own rootless daemon.

Otherwise each tier is one `podman run --rm` of its image with the tree mounted, and `--suites` names tiers. No tier
is given a processor limit; each is told all the jobs the run was handed, as `CARGO_BUILD_JOBS`, `RUST_TEST_THREADS`
and `NEXTEST_TEST_THREADS`, except where its `env` declares its own. A tier's
output goes to `<results>/<tier>.log`, and a red tier prints its command, its first error and its last 60
lines. Podman's own failure (exit 125) is `reason=container-run`, never a red. When the run is handed a deny
list, the file is mounted into the container and `SPIRA_TEST_DENY_LIST` names it there, over any value the
tier's `env` declares; a list that does not parse ends the run `reason=deny-list` before any tier starts.
Each tier's status is recorded as an event in `run.events` and, when `SPIRA_TESTENV_TIER_EVENTS` names a
file, appended there for the process that started the run. These runs are not verdict-cached. Tiers share
a per-repository warm build cache under a lock; a tier that finds it held waits, bounded by the cap, and
ends `reason=cache-wait` naming the holder.

**The shared compile cache.** When `SPIRA_SCCACHE_DAV_ADDR` is set, every tier's environment carries the
cache's URL as `SHARED_SCCACHE_ENDPOINT`: `http://host.containers.internal:<port>` in a tier's container, and
the host's LAN address for a tier with `needs`, which runs outside one. With the setting empty the variable
is absent. A tier's own `env` wins. Docker does not define `host.containers.internal` by itself, so on
`SPIRA_CONTAINER_BACKEND=docker` the name may not resolve in a tier's container.

**The container backend.** `SPIRA_CONTAINER_BACKEND` (`podman` or `docker`) selects what runs
a tier; with `docker`, `SPIRA_DOCKER_HOST` is the rootless daemon's `unix://` endpoint, and `DOCKER_HOST`,
`DOCKER_CONTEXT` and the client's own configuration never choose it. An unknown backend, or `docker` without an
endpoint, refuses naming the key. Before any tier starts the run checks the backend: the client runs, the
endpoint answers, the daemon is rootless and enforces the CPU and pids limits (it needs cgroup v2 with systemd),
and each tier's image resolves, pulled when absent, to an image ID that the tier then runs. When `docker info`
does not answer `CpuCfsQuota: true` (podman's Docker API never does on cgroup v2), the check runs one tier image
with `--cpus 0.5` and requires its `cpu.max` to read that quota. Any failure ends
`VERDICT FAULT rc=2 reason=container-backend` naming the backend, the endpoint, the cause and the fix, and
Podman is never tried instead. `container-backend.check.json` and `<tier>.container-backend.json` in the results
record the backend, endpoint, daemon identity and image ID at the check and at each tier's container; a difference is
a `container-backend` fault. The daemon's identity is the `Name`, `DockerRootDir` and endpoint of `docker info`, never
its `ID`, which podman's Docker API changes on every call; a daemon that reports no identity is refused. A Docker tier gets the mounts, environment, CPU share and pids limit a Podman tier
gets and nothing added; the warm cache is an overlay volume on the daemon, so the tier reads it and writes its
own layer. Docker has no `run --timeout`, so a watchdog process outside `testenv` removes the container once
it ends or reaches its bound, first writing how it ended to `<tier>.container-backend.exit`, which `testenv`
reads when the container is already gone. Everything `testenv` made carries the label `spira.testenv.owner=<container name>`, and a run's
cleanup and `session-reap` remove only those. The fixture container (`testenv container …`) runs on the selected
backend too: on Docker it starts systemd as init with the arguments of
[the fixture's security profile](#the-fixtures-security-profile), on the daemon's bridge, from the image ID the lookup resolved, and `up` refuses a
daemon it cannot show to be rootless. `testenv container running` lists the running containers of the selected backend.

### The container driver

`testenv container` owns the fixture container end to end, and a run drives it by starting its own
executable as a child.

| Verb | What it does |
|---|---|
| `up [--name N] [--checkout PATH] [--no-build] ...` | Acquire the image, wait for an admission slot, start the container with the checkout mounted, and wait for its init and its user session. `--state-volume` mounts a named volume over the user's data directory; `--nested-containers` lets the container run containers of its own (the tun device, no seccomp filter). Exit 66 when `--no-build` finds no image, 71 when no slot came free. |
| `down [--name N] [--volumes \| --volumes-of NAME] [--no-grace] [--force-foreign]` | Stop and remove the container. |
| `exec [--name N] [--user U] CMD...` | Replace this process with `podman exec`. |
| `probe [--name N]` | Check that the suite user's session manager is active in the container. |
| `tag [--tree PATH]` | Print the image tag. |
| `image [--tree PATH]` | Acquire the image and print its local reference. |
| `publish` | Push the image to `SPIRA_TESTENV_REGISTRY` under its tag. |
| `prune [--current REF]` | Remove superseded and dangling images and sweep the unit target volumes to their cap. |

The image's third-party tools are `flake.nix`'s `spira-env` and `spira-dev-env`; Rust and the system's
own packages are the image's. The tag is the first 12 hex digits of a hash over the Containerfile,
`flake.nix`, `flake.lock` and the pinned Rust channel, so a pulled image is exactly as good as a built one and
nothing floating is ever pushed. `tag` refuses, printing nothing, when any of them cannot be read.
Acquisition tries the local store, then a pull from the registry, then a build. At most
`SPIRA_TESTENV_MAX_CONCURRENT` containers carrying the label run at once (zero or less disables the limit);
`up` polls every `SPIRA_TESTENV_QUEUE_POLL` seconds and gives up after `SPIRA_TESTENV_QUEUE_TIMEOUT`. When
the checkout's `target/` holds symlinks to build directories elsewhere, those directories are mounted too,
since a bind mount keeps a symlink as a symlink. `up` records its caller's pid in the owner file unless a
caller claimed it first, and `down` refuses a container whose live owner is neither the caller nor an
ancestor of it, unless `--force-foreign` is given. After acquiring a new image the driver removes every
harness image except that one, the newest other one and the one the home repository's landing ref asks
for, and never anything a container uses.

#### The fixture's security profile

`SPIRA_TESTENV_FIXTURE_SECURITY` (`spira-config set spira.testenv_fixture_security '["builtin"]'`) is the list of
security arguments every fixture container `up` starts with, the round's sandbox probe included. `["builtin"]`
is Spira's own set: on Podman `--cap-add AUDIT_CONTROL`, `--security-opt unmask=/proc/*` and
`--security-opt apparmor=unconfined`; on Docker `--security-opt systempaths=unconfined` and
`--security-opt apparmor=unconfined`, with no capability added, since a rootless daemon need not offer one.
Any other value is the site's own engine arguments, one word to an element, passed as written in place of
that set on either backend, the first of them an option (they precede the image, where a bare word would be
run as the image); for example `'["--privileged"]'` or
`'["--security-opt", "seccomp=/etc/spira/fixture.json", "--cap-add", "SYS_ADMIN"]'`. An empty list, a
leading bare word, or an option testenv sets itself (network, name, cidfile, volume, label, pids, CPU and memory limits), is refused,
naming the key. The network, init options, limits, mounts and nested-runtime options do not change with it. A
warm spare booted under another value is discarded. A round runs under the controller's value, never the
tree's. A site qualifies its value by a round's probe passing: the fixture's init and user session come up and
`bwrap` runs in it as `spirauser`.

#### The fixture's network

`SPIRA_TESTENV_NETWORK` (`spira-config set spira.testenv_network`) sets the network of every fixture container
`up` starts. `default` is the backend's isolated network: `bridge` on rootless Docker and rootful Podman,
`pasta` without loopback forwarding on rootless Podman. `offline` is loopback alone, with no other interface
and no default route. Any other value refuses, naming the key. The rootless checks are the same under both.
A warm spare booted under the other profile is discarded. A round runs under the controller's value, never the
tree's, and its bubblewrap probe runs on the same network. Under `offline`, anything inside the fixture that
needs the network, such as fetching crates or a networked compiler cache, fails as that test's own failure.
This is separate from a check policy's `isolation = "offline"`, above, which covers registered checks only.

### Test databases

`testenv testdb` gives a test that needs a real database a private Dolt SQL server, started from a
pre-initialised template, so that no fixture shares a server, a data directory or a lock with another.
Every verb prints `KEY=value` lines on stdout on success and diagnostics on stderr; exit 0 done, 1 failed,
2 usage.

| Verb | What it does |
|---|---|
| `template (--bd B \| --schema F) --dolt D [--root R] [--cache C]` | Ensure the template exists under the root, copying it from the cache when the cache holds it. Prints its path, its key and its origin (`root`, `cache` or `built`). |
| `up --tag T (--bd B \| --schema F) --dolt D [--root R] [--owner PID]` | Make a fixture from the template and start its server. Prints the fixture's name, workspace, directory, port and pid, how long it took, and the absolute path of the store tool. |
| `reset --fixture F` | Return the fixture to exactly the template state. |
| `down --fixture F` | Stop the server and remove the fixture. A missing fixture is success. |
| `reap --fixture F --owner PID` | Internal: the watchdog that `up` detaches. |
| `embedded-check`, `embedded-up`, `embedded-borrow`, `embedded-reset`, `embedded-down` | The same lifecycle for a fixture on the store tool's embedded engine, with no server: a fresh directory with a baseline snapshot, a private copy of a baseline, a reset from the baseline, and removal. |

A template is `<root>/template-<key>/` holding the server's data directory, the store tool's workspace and a
`READY` marker. Its key covers the path, size and modification time of the two executables (or the content
of the schema file) and the recipe that builds it, so a new binary or a changed recipe gets a new template.
It is built once under an exclusive lock into a temporary sibling that is renamed into place, so a reader
sees a whole template or none. A fixture is `<root>/fx-<name>/` with its own copy of the data and
workspace and files recording the server's pid and port.

The rules a fixture's server lives by:

- Ready means the server sends its protocol greeting on a new connection from a socket that the recorded pid
  itself listens on, within 30 seconds. A bare connect is not readiness, and a greeting from another
  fixture's server on a port handed out twice is not accepted.
- The server runs in its own session with every inherited descriptor closed, so it cannot hold a caller's
  pipe open.
- A pid is signalled only while its command line still names the server and this fixture's config file. A
  zombie counts as gone.
- A port is chosen by binding port 0; if the server dies before it accepts, another port is tried, five
  times in all.
- Reset stops the server, replaces the data and workspace with fresh template copies and starts again, on
  the same port when it is free. This is exact, including for tables the database does not version.
- Unless the owner is 0, `up` detaches a watchdog that takes the fixture down when the owner pid dies,
  because a test killed by its timeout runs no cleanup.

Inside a run the root is on the container's tmpfs and `TESTDB_REQUIRE_TMPFS=1` is set, which makes
`template` and `up` refuse a root that is not on a tmpfs: a database that is deleted at the end of its test
gains nothing from reaching a disk, and its syncs would queue behind the host's writes. The host keeps
built templates in `<run>/testdb-templates`, mounted read-only into every run's container. A hit is copied
into the root; a copy that fails is discarded and the template is built, so the cache can make a run faster
but never wrong. After a build the host copies the template out and renames it into place, keeps the four
most recently used keys, and evicts by renaming an entry away before deleting it. When the template builds,
every suite runs against a private server fixture; when it does not, the run falls back to a shared
embedded baseline and still proceeds.

### Records, run state and warm slots

Record and judge. Each suite's result line is written as it finishes, timings go to the time-series files
and metrics (suites run, reds by class, slot wait, over-cap kills) to the metrics store, and the verdict line
is printed. After a batch the runner calls [`gate-diag`](../gate-diag/README.md) to write the reports. With resume configured, suites that already passed for the same tree and environment are
not run again. A record is bound to the tree, the image, the mode, the producer, the cargo profile, the
fixture network profile, the fixture security arguments, the container daemon and, for the unit tier, the
crate selection with its base, the runner and the tests the deny list leaves out. The executables are bound
by their bytes (`--artifacts`) and the running `testenv` by its hash; a round pass (`SPIRA_ROUND_BATCH_ID`
with `--artifacts`) builds both from its own checkout, so there they are bound by the tree and the
compiler's version report, wherever the build ran. A record filed under another binding is a miss, and a
doubt about any record runs the suite.

A run's state is the last event in `run.events`: `started`, `setup(<phase>)` or `verdict(<word>)`. Each
phase and suite is recorded once, nothing is accepted after a verdict, and a refused event names the state
and writes nothing. `testenv status` reads those events only, so no reader has to parse result files or the
run's output.

Warm slots keep the expensive part ready for runs with a deadline. A slot is a worktree with a container
that was booted on it before any run asked. A run that takes the slot's lock checks its tree out into the
slot and then claims the spare: it rewrites the owner file to itself and deletes the spare record before
using the container, so a spare is claimable at most once even if the run dies. The spare is used only if
it is running, carries the current image tag, reads back a nonce the run wrote into the slot (proof that it
mounts this checkout) and passes the probe. Otherwise it is discarded and the run boots its own container
on the slot. A unit run always boots its own, because a spare lacks the branch's target volume. The
claimed container is torn down at the end like any other: no container ever runs tests for two runs, so
isolation does not depend on cleaning one. When the run ends, however it ends, it spawns
`testenv warm refill <slot>` detached, with the slot's own tree as its harness because the caller's may be
gone by then. The refill waits for the slot lock, sweeps orphans, boots and probes a new spare, all within
`SPIRA_TESTENV_WARM_BOOT_TIMEOUT`, and writes the record last. A refill that fails leaves no record and the
next run boots cold.

## How it fails

| What is printed | Trigger | What clears it |
|---|---|---|
| `VERDICT FAULT rc=2 reason=usage` | Bad flags, or flags that exclude each other. | Fix the command line. |
| `reason=harness-missing` | The harness directory with `spira/testenv/Containerfile` cannot be found above the binary. | Set `SPIRA_TESTENV_HARNESS` or run from a release. |
| `reason=settings-refused` | A registered config key is missing or invalid, for example an unset or relative scratch root. | Fix the key. |
| `reason=no-tests-at-once`, `no-jobs` | The caller handed a `TESTENV_SUITES_AT_ONCE` or `CARGO_BUILD_JOBS` that is not a positive number, or a repository's declared tiers were handed no jobs (`CARGO_BUILD_JOBS`, or a gate trial's `GATE_STEP_JOBS`). An absent `TESTENV_SUITES_AT_ONCE` is, for now, `SPIRA_BATCH_MAXPAR` (else 2), and `unit-tests` handed no jobs gets, for now, 6. | State it; a builder gets it from the scheduler. |
| `reason=repo`, `base-ref`, `revision` | The repository name is not in the repo map, its landing ref cannot be resolved, or the branch does not resolve. | Fix the name or the repo map. |
| `reason=merge-conflict`, `base-merge` | The branch does not merge onto its landing ref. Nothing was tested. | Rebase the branch. |
| `reason=worktree` | No worktree could be prepared. | Read the message; check the scratch root. |
| `reason=unknown-suite` | A name given to `--suites` is not a suite in the suite directory, or not a declared tier. | Fix the list. |
| `reason=tests-without-unit-tier`, `tests-matched-none` | `--tests` with a `--suites` list that leaves the unit tier out; or a name that ran no test. | Add `unit-tests`, or correct the name. |
| `reason=unit-no-crates`, `unit-crates` | The unit tier selected no crate over a diff that is empty or touches Rust; or the crates could not be worked out. | Check the landing ref the diff is taken against. |
| `reason=deny-list` | The deny-list file handed to the run cannot be read or parsed. | Fix the caller. |
| `reason=artifacts-invalid`, `artifacts-stage` | The `--artifacts` directory is missing or lacks a required executable (named on stderr), or could not be copied. There is no fallback to building. | Supply the full set. |
| `reason=workspace-unreadable` | The tree's root `Cargo.toml` does not parse, so its binaries cannot be listed. | Fix the manifest. |
| `reason=repeat-refused` | A red is cached for this exact key. | Commit a fix, which changes the key, or pass a reason. |
| `reason=concurrent-run` | Another live run holds the same key's container. | Wait for it. |
| `reason=image-not-ready` | The image for this tree is absent; a run never builds it. | Build it once in the checkout with `cargo run -q --locked --release -p testenv -- container image --tree .`, or wait for the image workflow to publish it. |
| `reason=container-up`, `queue` | The container did not start or failed its probe; or no container slot came free in time. | Read the driver's lines on stderr, which name the resource closest to its limit. |
| `reason=deadline-<phase>`, `deadline-slot`, `deadline-suites` | Under `--deadline`: a setup phase overran its share, no run slot came free, or no suite finished. | Retry on a quieter host; the tree was not judged. |
| `reason=deadline-over-cap` | A dwarf's run passed a `--deadline` above the suite cap. | Drop the flag or narrow the run. |
| `rc=3 reason=stage`, `install` | A setup step inside the container failed. The step's output is in `fixture-fault.out`. | Runner fault; read that file. |
| `rc=3 reason=no-cargo`, `no-build-cache`, `artifacts-missing` | Cargo or the compilation cache is absent on the host, or cargo did not build into the expected directory. | Install the tool, or pass `--artifacts`. |
| `rc=3 reason=build-enospc`, `build-oom` | The build ran out of disk or was killed for memory. Not the tree's fault. | Free the resource. |
| `rc=4 reason=build` | The workspace under test does not compile. | Fix the branch. |
| `reason=build-hang` | A compile was still running at `SPIRA_TESTENV_BUILD_HANG_SECS`. | Retry; inspect the build log. |
| `reason=container-died`, `exec-storm`, `user-account`, `exec-lost`, `disk-full` | The container or podman failed under the suites. The line names the container, and says "state unknown" when the lookup itself failed rather than claim an exit status it never read. | Retry; the tree was not judged. |
| `reason=container-backend` | The selected backend is missing or unfit, or the daemon or image a tier found is not the one the check recorded. | Fix what the line names; select `podman` to run without Docker. |
| `reason=container-run`, `cache-wait`, `no-test-entry`, `test-entry-invalid` | For a repository with its own tiers: podman failed, the warm cache stayed held, or the declaration is absent or does not parse. | Fix the declaration or wait. |
| `reason=declaration` | Git could not read the declaration of the commit under test. The line above carries Git's error. | Repair the repository or retry; the tree was not judged. |
| `reason=over-cap` | The run exceeded its cap and stopped itself, or the cap check killed it. | Narrow the selection or raise the cap. |
| `reason=interrupted` | The run received a signal. | None. |
| `reason=preflight` | A suite about to run names a host requirement the host lacks. The missing items are listed above the line. | Install them; `testenv preflight` checks ahead of time. |
| `VERDICT EMPTY` | Every selected suite was skipped. | Check why they skipped. |
| `rc=101 reason=exit-101` | The runner panicked. | Report it; the tree was not judged. |

A caller must treat exits 2 and 3 as "not judged" and exit 4 as the branch's fault. The gate maps 2 and 3,
and a missing binary, to `NO_VERDICT`.

## How it is tested

Unit tests sit beside each module and cover suite lists, scheduling, keys, result parsing, phases, settings
refusals and the warm-slot state machine using fake clocks, temporary directories and scripted command
results. Integration tests behind the `integration` feature (`lint_registry`, `lint_unreadable`, `target_reap_cli`,
`test_sandbox`, `unit_tests_script`, `watch_topics`) run the real binaries. The run's orchestration is tested
against a fake container runtime, and the container driver against a fake host, so neither needs podman.
The test-database module tests its key, config rendering, port rewriting, process identity and the
template cache without a server; its tests of a real template, fixture, reset and watchdog need the store
tool and Dolt on `PATH` and are marked ignored. Full container runs are exercised by the gate and by rounds
rather than by this crate's own tests.
