# gate

The certification gate judges one branch of one repository and prints a verdict. It exists so that a branch
is only ever landed on a tree that was built and tested as it will exist after landing: the gate merges the
branch onto its landing ref (the ref the branch will land on), runs the repository's own gate definition
against that merged tree, and, when the result is red, runs the landing ref alone to decide whether the red
belongs to the branch or was already there. Dwarves (worker sessions) call it on their own branch before
submitting, and [`gate-worker`](../gate-worker/README.md) calls it for the landing pass. It calls git, the
lifecycle store's door `spira-lc`, [`testenv`](../testenv/README.md),
[`spira-lint`](../spira-lint/README.md) and [`test-registry`](../test-registry/README.md). The group is
described in [Gates and tests](../docs/components/gates-and-tests.md).

## Interface

The crate builds one program, `gate`, and a library other crates link for its pure parts.

| Invocation | What it does |
|---|---|
| `gate [--home <dir>] [--release-bins] <branch> [repo-name]` | Judge the branch. `--release-bins` also builds the workspace's release binaries after a PASS. |
| `gate --definition [--json] [repo]` | Print the gate command the landing ref defines, without running it; `--json` prints `{land, source, command, build_tier}` instead. Exit 1 names why it cannot. |
| `gate fences --tree <dir> [--bin-dir <dir>]` | Print `name<TAB>command` for each fence step of the tree's definition. |
| `gate lint-run --tree <dir> --base <ref> [--bead <id>] [--lint <program>]` | Run the tree's spira-lint step before a submit, with the deny list and item the gate hands it; a red run is repeated on the fork point from `<ref>` and what is there too is inherited. With `CARGO_TARGET_DIR` set, that fork point is checked out in a kept clone under it. Exit 0 pass, 1 finding or silent fence, 4 an input could not be had, 75 the linter did not build or could not judge the tree (git did not answer). |
| `gate fence-run <name> --repo <root> --tip <sha> --base <ref> [--left-to-gate]` | Run one fence in a throwaway clone, which registers nothing in the repository. A program the fence reads comes from the release; one the release lacks is a refusal naming it (exit 2), not a finding. `--left-to-gate` is `work checks`' own: it leaves out the step that starts `gate spawn-tally` (a compile), printing that the gate judges it; the gate, the round's fence list, the submit proof and the subset trial run it. Besides that, a finding of `lifecycle-guard`, or of `fixture-config` (the `gate` fence), when the branch changes that check's source (`lifecycle-guard/src/`; `gate/src/fixture.rs`, `spira-config/src/`) is printed with the changed file and passes, and a step calling a `gate` subcommand this gate does not list passes without starting the gate: the gate judges both with the branch's own program. An unreadable diff excuses nothing. Without the flag, as the submit proof and the round's subset trial run it, a finding is always a fail. With an absolute `CARGO_TARGET_DIR`, the clone is kept at `<dir>/fence-tree/<name>`: only files that differ from the last tip are rewritten, so a compiling fence reuses its build. Exit 0 pass, 1 fail, 2 could not run. |
| `gate testenv-image --tree <dir> --base <rev>` | Get the testenv image of a tree whose diff changes an input of its tag (`spira_config::recipe::TAG_INPUTS`): present in the container store, else pulled, else built. A build that fails on a step of the tree is exit 1 (the gate's red `image-build`, with the failing step); one that cannot run (backend unreachable, host out of disk) is exit 75; a diff that changes no input is a pass after the diff. With `GATE_IMAGE_RECORD` set, as the gate sets it, an absent image is built by a detached supervisor alongside the tests and the engine settles its record after them: red is the gate's red, a build still running is left to the batcher on the PASS. Under `work checks` (`gate fence-run --left-to-gate`) an absent image starts no build: the step passes, naming the build as deferred to the round. Otherwise (the round, the submit proof, the subset trial) the step waits for the build. `spira/testenv-image.sh` runs it. |
| `gate fixture-config --tree <dir> [--base <rev>]` | Check that the test fixture config resolves against the tree's config registry and the landing ref's. |
| `gate spawn-tally --tree <dir> --base <rev>` | Refuse a direct `std::process::Command` start, uncounted, in the library code of a crate `spira-runtime` links, among those `<base>...HEAD` touches. It builds in `spawn-tally/` under `CARGO_TARGET_DIR`, apart from any other clippy, and reuses it. Clippy reads a copy of the fence's config kept under cargo's home, named by its content, so a build directory used from another tree or moved checks only what changed. Exit 0 pass, 1 fail, 75 clippy could not judge, 2 usage. `work checks` does not run it: the gate and the round judge it, and the builder's prompt carries its rule. |
| `gate check-crates [--repo <r>]` | Read changed paths on stdin and print the cargo packages `cargo check` must cover, one per line, or `--workspace`. `spira/build-fence.sh` calls it. It reads no harness config. Exit 0 answered, 2 usage, 75 the workspace cannot be read. |
| `gate test-review <item>...` | Prepare the test code reviewer's pack for each named item, run one session over it under `spira/runes/test-code-reviewer.md` with no tools, and print the pack's path and the verdict: clean, send-backs (file, line, question, evidence) or none. A landed item is reviewed as its landing merge against its first parent; any other as its branch tip against its merge base with the landing ref. The model is `SPIRA_TEST_REVIEW_MODEL`, the cutoff `SPIRA_TEST_REVIEW_CUTOFF_SECS`; a session past the cutoff or answering outside the form gives no verdict. It changes nothing but the pack, written under `$SPIRA_RUN/test-review/`. An item that gets no pack, an argument unsafe as a file or ref name included, is named on stderr with the reason and the others are still reviewed. Exit 0 every item got a pack, 1 one did not or a key is missing, 2 no item given. |
| `gate status <bead>` | Print the gate's state-machine record as JSON. Exit 0 read, 1 no record, 2 usage. |
| `gate cancel <bead> [--why <text>]` | Leave a cancel request that the running gate honours at its next check. Exit 0 requested, 1 refused, 2 usage. |
| `gate [--home <dir>] prebuild [repo]` | Make the pool's landed directory hold the landing ref's commit. The landing starts it; run it by hand when that failed. It takes the build a host round kept of that tree and compiles nothing; with none, it says why and compiles the commit as a unit gate compiles, over every crate. Its clippy build is `gate spawn-tally --tree <dir> --all`. Exit 0 built or already built, 1 it names why. |

The harness directory comes from `--home`, else `SPIRA_HOME`, else `$SPIRA_RELEASE/spira`; with none the
program exits 2. `status` and `cancel` need `SPIRA_RUN`. A judging run with no branch argument prints usage
and exits 1. `repo-name` defaults to the harness's home repository.

`gate status` prints `id`, `branch`, `repo`, `state`, `reason`, `since`, `age_s`, `cancel_requested` and the
list of `events` (each a state, a reason and a time). A bead with no record, or whose record is already at
`verdict`, cannot be cancelled; the refusal names the state. Cancelling signals no process: the running gate
reads the request in its waits and while a phase runs.

A judging run always ends with one line on stderr, and its exit code says the same thing:

| Verdict | Exit | Meaning |
|---|---|---|
| `PASS` | 0 | The merged tree passed, or its only reds are also red on the landing ref. |
| `FAIL` | 1 | The branch is at fault, with evidence. |
| `NO_VERDICT` | 75 | The gate could not judge (infrastructure, timeout, missing input). Nothing is known about the branch. |
| `BASE_FAIL` | 76 | The landing ref is red by itself. |

The line has the form `gate: VERDICT=<verdict> reason=<reason> branch=<b> repo=<r> suite=<s> ran=<what>`.
`suite` is the first red unit (a fence, a suite, a test phase) or `-`. `ran` names what the trial judged by:
`gate.steps`, `testenv:<tiers>`, `column`, `syntax`, or `-` when the run ended before the definition resolved.
The message that explains the verdict is printed before this line, which is always the last one. The two
verdicts printed outside the engine (`cgroup-unavailable` and `exit-101`) carry no `ran` field.

For a repository with an operator-registered check policy (`spira-config repo policy`), the gate runs every
registered check through `testenv` on the candidate merged onto its landing ref, and nothing the candidate
changes in its tree (`gate.steps`, `.spira/testenv.toml`, the repo-map gate column) chooses, adds or removes
one. Each fixture is checked against its registered digest before any check starts; a fixture that is
missing, unreadable or of another digest is `NO_VERDICT reason=fixture`, naming it and both digests, and a
policy that cannot be read is `NO_VERDICT reason=policy`; neither falls back to the tree. The base trial
runs the same policy on the landing ref. The policy's identity (a digest over the checks and the digests of
the fixtures they name) is part of the verdict key, the cached verdict, the tree certificate (with each
fixture's name and digest) and the verdict line (`ran=policy:<checks> policy=<identity>`), so a cached pass or
red counts only while the identity in force equals the recorded one. `gate --definition --json` reports
`source` `policy`. A check whose `argv` runs a script from the candidate's tree leaves that script in the
candidate's hands. A repository with no policy is gated as before.

Config keys it reads include `SPIRA_REPO_MAP`, `SPIRA_GATE_BUDGET`, `SPIRA_GATE_DEADLINE`,
`SPIRA_GATE_TIMEOUT`, `SPIRA_GATE_LOCK_WAIT`, `SPIRA_GATE_BUILD_STALL`,
`SPIRA_GATE_TARGET_CAP_MIB`, `SPIRA_GATE_TARGET_ROOT`, `SPIRA_GATE_CPU_QUOTA`, `SPIRA_GATE_LOG`,
`SPIRA_CERTIFY_PAR`, `SPIRA_VERDICTS`, `SPIRA_VERDICT_TTL`, `SPIRA_TMPFS_SHED_FREE_MIB`,
`SPIRA_GATE_BUILDER_DIR_WAIT_SECS`, `SPIRA_GATE_REBUILD_EXPLAIN_SECS`, `SPIRA_PATH`, `SPIRA_BUILD_CACHE`, and the unit and
integration test deadlines (`SPIRA_UNIT_TEST_DEADLINE_SECS`, `SPIRA_INTEGRATION_TEST_DEADLINE_SECS` and
their `_PERIODS` companions). `SPIRA_GATE_BUDGET`, `SPIRA_GATE_DEADLINE`, `SPIRA_GATE_BUILD_STALL`, the cap on
selected crates and the per-test deadlines have no built-in fallback: a value that is not a number is a
refusal (`reason=config`), or for the crate cap a fall back to the whole gate command. Per repository, the gate
reads `[repo.<name>] gate_mode` (`suites`, `unit` or `fences`; absent means `suites`) from the configuration
document.

From its caller's environment the gate takes `SPIRA_GATE_BEAD` (the bead being judged: it selects the
state-machine record, the ejected-suites file, which is part of the verdict key, and where the result is
recorded),
`SPIRA_GATE_CALLER` (recorded as `by=` in cache entries and certificates; the branch name when unset) and
`SPIRA_GATE_ALL=1` (run the whole gate command whatever the mode).

The gate command itself runs under an emptied environment that the gate fills in. The variables a
`gate.steps` author can rely on are `SPIRA_GATE_REPO` (the repository's checkout), `SPIRA_GATE_REPO_NAME`,
`SPIRA_GATE_BRANCH`, `SPIRA_GATE_BASE`, `SPIRA_GATE_BEAD`, `SPIRA_GATE_SELECT_HEAD`, `SPIRA_GATE_FILES` (the
changed files), `SPIRA_GATE_STEPS`, `SPIRA_GATE_BUDGET`, `SPIRA_GATE_ALL`,
`SPIRA_TEST_DENY_LIST`, `SPIRA_RUN`, `SPIRA_RELEASE`, `SPIRA_TOML`, and one variable per `bin` directive.
Four of them need care:

| Variable | Value |
|---|---|
| `SPIRA_GATE_BASE` | The commit the landing ref resolved to when the gate started, never the ref's name. |
| `SPIRA_GATE_BRANCH` | The revision under test: the branch when the landing ref is its ancestor, otherwise the id of the merge commit. In the base trial it is the pinned landing commit. |
| `SPIRA_GATE_SELECT_HEAD` | Always the branch, so a step that asks what the branch changed still can. |
| `SPIRA_GATE_STEPS` | An empty file per trial. A gate command may append `<step name><TAB><unix seconds>` as each step starts; the gate reads the longest step into the log as `slowest_step=<name>:<secs>`. A gate string that is an `&&` chain of steps does this itself: it appends each step's name as it starts, and a reserved `<END>` line when the chain ends, so the last step is not charged with the phases that follow. |

`PATH` in that environment is set outright, never inherited: the release's `bin` and `spira` directories,
the system directories, then the entries of `SPIRA_PATH` (where cargo lives). A bare tool name in a step is
therefore the running release's. `TMPDIR` is a directory private to the trial, and `SPIRA_ADMISSION=gate`
tells every program the trial starts that it runs on the gate's admission slot and takes none of its own.

It publishes the retained state topic `gate/<repo>/<bead>` and the chatter topic `test/<id>/red`, writes a
`gate-run` row to the time-series files, and sends `test.result` records to the log collector.
A run that ends `cancelled` publishes no `test/` topic and sends no `fail` or `timeout` record.

Library entry points used elsewhere: `def` (parsing `gate.steps`), `compose`, `cert` (tree certificates, read
by the landing queue), `flip` (shared with the round), `fences`, `section` (the `Gate/gate` desired-state
section), `unitrecord`, `testevents` and `real` (used by [`gate-diag`](../gate-diag/README.md)).

## State it owns

| Path | Content |
|---|---|
| `<verdicts>/<key>` | A cached PASS for one verdict key, valid for `SPIRA_VERDICT_TTL`. `<verdicts>` is `SPIRA_VERDICTS`, else `<run>/verdicts`. |
| `<verdicts>/red/<key>` | A cached red with its evidence, replayed instead of re-running. Only `FAIL branch-red` and `BASE_FAIL base-red` are recorded. |
| `<verdicts>/fences/<repo>/<tree>` | Fences already passed for a tree. |
| `<verdicts>/trees/<repo>/<tree>` | The tree certificate: `key=value` lines recording which source (gate PASS, round GREEN, lint only) certified this exact tree. |
| `<run>/gate-machine/<id>.json`, `<id>.cancel` | The state-machine record of one gate, and a cancel request for it. |
| `<run>/gate-admission/slot.<n>.lock`, `slot.<n>.holder` | Host-wide admission slots. The lock file is held by `flock` for the trial; the holder file is one advisory line naming the pid, its start time and the branch, read by whoever prints who holds the pool. |
| `<run>/worktree/.gate.<repo>.<key>` | The gate's worktree (a detached checkout), with `.lock`, `.lock.holder` and a private `.tmp`. `<key>` is the branch name with every character outside letters, digits, `.` and `-` replaced by `-`. |
| `<gate worktree>/target/tree-tools/<tree id>/` | The `bin` programs built from one tree, with a `TREE` file holding that tree id. |
| `<target root>/<gate worktree name>/` | The worktree's build directories (`debug`, `release`, `tree-tools`, `spawn-tally`), which `target/` links to. `<target root>` is `SPIRA_GATE_TARGET_ROOT`, a RAM-backed filesystem. |
| `<target root>/host-round/` | The host round's `debug` and `spawn-tally` build directories, which its checkout's `target/` links to, and under `built/<tree id>/` up to two green rounds' builds (or why there is none) until a landing takes one. The bytes nothing else links count toward `SPIRA_GATE_TARGET_CAP_MIB`; it is never evicted or reaped. |

A cached PASS, a cached red and a fences pass are each used only while their [outside inputs](#outside-inputs)
answer as recorded.
| `<target root>/warm-debug/<repo>/` | Up to two `debug` build directories handed on by finished gates, each with its `spawn-tally` build and the commit it was built from. |
| `$CARGO_HOME/spira-spawn-tally/<content hash>/clippy.toml` | The `spawn-tally` fence's clippy config, as clippy reads it. Never rewritten. |
| `<run>/gate.log` (or `SPIRA_GATE_LOG`) | One line per gate: time, repo, branch, `waited=`, `ran=`, `rc=`, reason, `compose=`, `phases=<phase>:<secs>,…` (`judge` is each gate judge session's wall, `judge-rerun` the wall of its reruns within it), `tools=<package>:release` or `<package>:tree(<first touched path or unreadable input>)` per `bin` package, comma-separated, `test_clock=`, and when they apply `outside=setup:<secs>,wrapup:<secs>[,take_on:<secs>][,hand_on:<secs>][,prebuild_wait:<secs>]` (the seconds of `ran=` no phase holds: before the first phase, and after the verdict; `take_on` and `hand_on` are the measured spans, within them, of preparing the build directory and of releasing it, absent for a gate that prepared none; `prebuild_wait` is the part of the setup a gate spent waiting for a running `gate prebuild` of a commit its tree holds, left out of `take_on` and present only on a gate that waited), `test_binaries_linked=` and `test_binaries_reused=` (the test programs the build linked, and those it listed that were already linked), `slowest_step=`, `reruns=`, `out=`, and `rebuilt_<phase>=` ([Why a kept directory compiled](#why-a-kept-directory-compiled)). |
| `<run>/tsd/gate-out-<time>.log` | The whole output of a gate that did not pass, cut to its last mebibyte; the newest 50 are kept. The `out=` field of the log line names it. |

## How it works

A gate definition is the file `gate.steps` at the root of the repository. The gate reads it from the tree it
judges, which is the branch merged onto the landing ref, so a branch that adds, changes or removes a step is
judged by the definition it would land with. The base trial reads the landing ref's own copy. It has three
directives and `#` comments; any other line is a refusal. `step <command>` adds a shell command; the steps run
in order joined by `&&`. `bin <VAR> <package>` names a program of the workspace the steps need and the variable
that will hold its path. `own <path>` names a path that, when a branch changes it, means the branch changes
the gate itself (a trailing `/` makes it a directory prefix). `own` changes nothing in a trial: the landing
queue reads it from the landing ref when it decides what may enter a round.

Which definition applies is decided from both sides:

| Landing ref has `gate.steps` | Merged tree has it | The gate runs |
|---|---|---|
| no | no | The tiers declared in `.spira/testenv.toml` when the repository lands by the local queue and declares a `ci_entry`; otherwise the gate column of the repo map. An empty column passes as `syntax-only`. |
| no | yes | The tree's definition. |
| yes | yes | The tree's definition. A non-empty gate column is ignored with a warning. |
| yes | no | Nothing: `FAIL reason=gate-definition`. Deleting the definition is not a way through the gate. |

The same rule protects a testenv declaration: once the landing ref declares its tiers, a tree that drops the
declaration is refused. A tree definition that does not parse, or has no step, is the branch's fault when the
landing ref's own parses and the landing ref's fault (`BASE_FAIL reason=base-gate-definition`) when it does
not. Every `bash <path>` a tree definition names must be a file of the merged tree, so a branch that deletes
a fence script removes its `step` line in the same commit; for a column the file must exist on the landing
ref.

The trial proceeds through the states `queued`, `admitted`, `rebased`, `fences`, `trial` and `verdict`, each
recorded with a reason and a time in the state-machine record. A composition that runs fences and suites as
one command goes from `rebased` straight to `trial`, and any state may go to `verdict`. A move the table does
not allow, or a record that cannot be written, ends the run `NO_VERDICT reason=machine-fault`: the gate does
not judge what it cannot record. A gate killed outright cannot record its end, so its record stays at the
state it died in with a growing `age_s`.

1. Preconditions. The repo map is read, `PATH` is built from the release, and the landing ref is resolved to
   a commit once. Every later read uses that commit and never the ref's name: the changed-file list, the
   merge, the gate command's `SPIRA_GATE_BASE`, and the base trial. The ref moves while a trial runs, and a
   base trial against a newer base would charge the branch with a red that the base it was merged onto
   shares.
2. Merge. The branch is merged onto the pinned commit without touching a worktree. A conflict is
   settled by the round's resolver (`rebase_stale::merge_into`, standard rules) in a scratch worktree and the
   resolution commit is judged: its tip is the revision under test, no branch moves, and the output carries a
   proof note per resolved file. Only a conflict the rules cannot settle is `FAIL reason=no-rebase`, quoting the
   hunks and naming the paths; a resolver that cannot run is `NO_VERDICT merge-failed`. When the landing ref is an ancestor of the branch the
   revision under test is the branch itself; otherwise it is an unreferenced merge commit made with a fixed
   identity and date, so the same pair of commits always yields the same commit id.
3. Cheap checks. Every changed shell file must parse as it would land, the merged tree must not hold bead
   data, the branch must not bring in a foreign harness, and every commit must cite a bead that exists.
4. Definition and key. The definition is resolved and a verdict key computed: a hash of the repository, the
   merged tree, the changed files, the gate command with its `bin` lines, the harness, the bead, the ejected
   suites and the deny list. The gate mode is part of the command text hashed for `unit` and `fences`, so a
   pass under one mode never answers for another. Because the merged tree is in the key, a landing ref that
   moves retires earlier verdicts. A cached PASS younger than `SPIRA_VERDICT_TTL` ends the run with
   `PASS reason=cached` before admission; a cached red is replayed with its evidence.
5. Admission. The gate waits for a host-wide slot, then locks its worktree and checks the revision under
   test out into it, proving the checkout by reading the worktree's head back.
6. Composition. `compose` classifies each changed path and the gate mode decides what must run (the tables
   below).
7. Tools. Each program named by `bin` comes from the active release unless the branch touches its own
   source, in which case that one is built from the tree (see "Tools").
8. Run. The tools, the fences, the build and the tests run as separate phases. A unit composition builds the
   selected crates' test binaries and then runs two tiers with `cargo nextest`, one process per test, inside
   the test sandbox (`tools/test-sandbox/runner`): the unit tier is the crates' library and binary targets,
   and the integration tier is their `tests/` targets, which include the simulator's scenarios. The build and
   both tiers select with `--tests`, so a target marked `test = false` is not linked. Each tier has
   its own per-test deadline. Tests on the deny list are left out. A sandbox that cannot start `cargo nextest`
   is no verdict, never a red.
9. Attribution. On a red, the gate decides whose it is (see "Whose red it is").
10. Finish. The verdict is printed, cached, logged, published and, when a bead is named and the branch tip
    resolved, recorded on the bead through `spira-lc certify` as `pass`, `red` or `infra` (no verdict, or a
    red landing ref). What the lifecycle came to hold is the run's `recording` (`applied`, `already-applied`,
    `refused`, `unavailable` or `not-attempted`), read from `spira-lc certify`'s exit code and typed answer
    and saved in `gate status` and the `gate/<repo>/<bead>` payload beside the verdict, which it never
    changes; a call that returned no answer reads the bead's row once, and writes once more only when the
    row is still SUBMITTED at the tested tip. A refusal for a tip the row has left adds `tip-mismatch` to
    the run's `recording` line in the gate log. A PASS writes the tree certificate and keeps the
    worktree for its build fingerprints; any other verdict removes the worktree.

### What a branch touches decides what runs

Each changed path, read from the diff between the pinned landing commit and the revision under test, gets
one class. The first match wins.

| Class | Paths |
|---|---|
| crate | Inside a workspace member's directory; the deepest member wins. |
| workspace | Root `Cargo.toml`, `Cargo.lock`, `rust-toolchain`, `rust-toolchain.toml`, `Makefile`, `clippy.toml`, `.cargo/`. Touches every member. |
| doc | `docs/`, `wiki/`, any `*.md` or `*.txt`. |
| suite | `spira/test-*`, `spira/testlib/`. |
| registry | The config registry and delta under `spira/` (`conf.d`, `conf.toml.d`, `config-delta.d`, `config-delta.toml`). |
| script | `*.sh`, `*.bash`, `*.py`, or any file with the executable bit on either side. |
| units | `systemd/`. |
| config | Anything else. |

A path that is not in a crate can still select crates: the crates whose tests read it (unit templates, the
config registry) are added to the selection.

| Mode and branch | Composition | What runs |
|---|---|---|
| `suites`, any branch | `suites(mode)` | The gate command, whole. The diff and the workspace graph are not read. |
| `unit` or `fences`, `SPIRA_GATE_ALL=1` | `suites(gate-all)` | The gate command, whole. |
| `unit`, a script touched | `suites(script)` | The gate command, whole. |
| `unit`, the workspace graph unreadable | `suites(no-metadata)` | The gate command, whole: what cannot be judged gets the stronger check. |
| `unit` or `fences`, crates touched | `unit` | The fences, then the build and test phases over the selected crates. |
| `unit` or `fences`, nothing buildable | `fences` | The fences only. |

Under `fences` the gate command loses its suites step, and every `bin` that only that step read, before the
key is computed; a script or a workspace-wide input adds no crate there. A configuration document that does
not validate is reported on stderr and read as `suites`, so a typing mistake cannot buy a cheaper gate. A
repository gated through its testenv declaration composes as suites whatever the mode.

The selected crates are the touched ones plus every member that depends on one of them, directly or through
others, however many that is: no crate count narrows it, and the test deadline is what bounds the gate. A
workspace-wide input selects every member.

A unit composition drops the step `bash spira/build-fence.sh` from the gate command wherever it is a whole
element of the `&&` chain, because its own build phase is the compile check; every other composition runs the
command as written. The build phase is `cargo test --no-run` with the test phase's flags, so the test phase
recompiles nothing. A crate whose tests launch another crate's program declares it in
`[package.metadata.spira] test-bins`; those programs are built ahead of the tests, and the gate checks that
each is a file in `target/debug` before the test phase and again after a red one. One that is absent ends the
trial `NO_VERDICT reason=target-vanished`, so a red caused by a missing binary is never stored.

Every step of a plain `&&` chain runs even after an earlier one fails, each printing a
`gate-step <ok|RED> rc=<n> :: <unit>` line, so a red fence does not hide what the later steps would have
said. The exit status is the first non-zero one, except that a step's "could not judge" status wins.

### Tools

A trial's tools must provably be the tree's own or the active release's. The choice is made per run and per
`bin` package. A tool's source is what its build reads: in each workspace member it is built from (the package and its
normal and build dependencies), the `.rs` files, `Cargo.toml`, any target `path` of the manifest, and any file a source
includes (`include_str!`, `include_bytes!`, `include!`, `path =`); in the whole workspace, the root `Cargo.toml`, the
toolchain pin and `.cargo/`; and the `Cargo.lock` entries its build resolves. A member's `tests/`, `benches/` and `examples/`
files, its markdown and its `task.toml` are not read unless included, or read from outside the crate by a closure source.
A member with a build script, an include whose path is not a literal, or a manifest or directory the gate cannot read
counts whole. A tool whose source the branch touches is built from the tree;
every other is the release's, so a branch that changes only `runtime/` rebuilds the tools built from
`runtime` and not `spira-lint`. A `Cargo.lock` change counts for a tool only when the lock entries reached
from its members (workspace members outside its closure left out) differ between base and branch, so a
branch that adds an unrelated crate keeps the release's tools. A diff, a workspace graph or a `Cargo.lock`
that cannot be read builds from the tree. The log line names each tool in `gate.steps` order, as
`tools=spira-lint:release,testenv:tree(runtime/src/engine.rs),…`: `tree(<the first touched path, or the
unreadable input>)`; stderr says the same, one line per tool. The tools phase's seconds are in
`phases=tools:<secs>`.

In a unit trial the tools phase runs the build phase's `--bins` command, with the tree-built `bin` packages added to its
selection, so that command is fresh when the build phase repeats it and no unit is compiled once for the tools
and again for the tests. What makes that true of the test build, which selects fewer packages and the
dev-dependencies too, is the workspace's [`spira-unify`](../unify/README.md): the unit selection includes it,
so every command of the trial, a rerun of a red test among them, resolves the same features. The compile is therefore timed in the tools phase: its `--timings` report counts in
`compiled=`, `slowest=` and `twice=`, and its seconds in the build folder's first build. A compile error in
any selected package therefore ends the trial at `tools`, before any fence has reported. Every other trial
builds only the tree-built `bin` packages. A trial with no tree-built tool has no tools phase.

Tools built from the tree are copied into `target/tree-tools/<tree id>/` with a `TREE` stamp, and the steps
get that path. Before the build the gate requires the worktree's head tree to equal the tree the trial
judges; before any step runs it re-reads the stamp and checks every package is there. A keyed directory is
reused only for the same tree id; release tools are neither copied there nor counted in its proof. Any
mismatch is `NO_VERDICT reason=tools-unattributed`, as is an active release whose `bin` lacks, or holds not
executable, a release tool the steps name; that tool is never built from the tree in its place. The base
trial changes nothing, so it takes the release's tools, and they are checked the same way.

### Builds

Every build a trial runs compiles through the host's compiler cache, resolved on the `PATH` the gate command
gets. A trial that builds in the tree (a `bin` line, a unit composition, `--release-bins`) and finds no cache
is `NO_VERDICT reason=no-build-cache` before anything builds; `SPIRA_BUILD_CACHE=off` opts out and says so.
The worktree's build directories are links into `SPIRA_GATE_TARGET_ROOT`. Directories no worktree owns are
removed, the least recently used unlocked ones are evicted past `SPIRA_GATE_TARGET_CAP_MIB`, and a build
whose output shows a full filesystem or an exhausted quota is `NO_VERDICT reason=scratch-short`, never a red.

A finished gate hands its `debug` build directory to a small pool with the commit it was built from and the
selective clean's record of that tree, and the `spawn-tally` fence's clippy build with it, which the same record
judges; a gate in its builder's directory uses the one the builder's own checks left there. The next gate of the same repository whose own directory is empty adopts
the nearest one, ages the modification time of every tracked file that did not change between that commit and
its own, and cleans each crate whose bytes differ from the record, so cargo rebuilds only what differs. A gate that
takes on a directory another tree built also drops each unit whose compile read a path of that tree, never a
downloaded package's: such a package reads nothing of a tree, though its `OUT_DIR` lies under one. For those
packages the paths their fingerprint, dep-info and build-script record name under the other tree are rewritten to
the gate's own, so the first compile does not rebuild them for a missing `OUT_DIR` file. The
repository's last pooled directory is cloned rather than moved, so gates running at once all start warm. A gate
that built in its builder's directory copies it into the pool: bytes of its own for every file, since the
builder can write into what is only linked. It hashes each compiled file when the build ends; a copy that no
longer matches, or was not there then, is left out, and the rest are listed in `builder-copied`. An adoption
removes a listed file whose bytes changed, and a gate that links over one drops its line.

A clone shares the build output instead of copying it. The libraries, metadata and programs, which cargo, rustc
and the linker only ever replace with new files, are hard links. Whatever they write into (dep-info, split debug
info, fingerprints, a build script's output, the selective clean's record) gets bytes of its own, because a
shared one would let one gate's build change a unit another gate reads. `incremental` stays behind. A pool and a
builder's directory on different filesystems cannot be linked: that gate says so and hands nothing on.

A directory a gate handed on was built before whatever has landed since, so each gate after a landing would
compile it again. The pool instead keeps a `landed-*` directory, with the prebuild's lock and the commit it is
handing on, which every gate that adopts it clones and only the next landing's displaces. A gate whose tree
holds the commit a running prebuild has claimed waits for it. A builder's directory is passed over when the
landed directory holds a commit the tree has and the builder's checks did not, unless the gate is at
the very tip the builder tested. The pool's cap bounds the
landed directory like the others, and it is evicted after them.

`gate prebuild` fills it after each landing. A round on this host compiles under the gates' own profile (`dev`),
runs their selective clean, and builds under the target root, so a green round's build is kept by links, with
the clean's record, under its tree id. The prebuild of a commit with that tree moves it into the pool: the tree
id and the record are what show it is of the landed bytes. With nothing to take (the round ran on a VM or an
executor, no record, another filesystem, another `rustc`, or no round built the tree) the prebuild logs that
reason and compiles. It reads the landing ref under its lock, so landings that queue behind one are one build,
of the newest.

A round on this host takes from the pool in the other direction (`round-vm take-programs`, after its release
build and before its test build): the entry nearest its checkout is shared into a staging directory, each
`builder-copied` file whose bytes no longer match its hash is removed, and the directory is aged and cleaned
as a gate's adoption is. It then replaces the round's `debug` and `spawn-tally`, so cargo links only what
differs. The record is copied into the checkout, which may be on another filesystem; a swap that fails part
way leaves the round neither build. The entry stays pooled, and a builder's folder is never read. With nothing to take (an empty pool,
a commit the round cannot fetch, a failed clean, a VM or executor round) the round links as without one.

Anything uncertain (an unreadable commit, a path that cannot be resolved, a failed clean) discards the
directory: a cold build is slow, a wrongly warm one is a wrong verdict. A unit gate for a bead also waits up to
`SPIRA_GATE_BUILDER_DIR_WAIT_SECS` for that bead's own session to release its build directory and then builds
in it; a submitted session's directory is kept from other sessions for its gate. When the directory cannot be
used the gate says why and builds as it would without one.

A gate that prepared a build directory and did not build in the builder's names the reason in its log line,
`builder_unused=`: `not-a-unit-gate`, `no-wait-configured`, `no-bead`, `no-build-dir-recorded`, `no-tmpfs`,
`built-without-<commit>` (passed over for the landed directory), `held`, `taken`, `gone` or `unusable`.

#### Why a kept directory compiled

A unit gate whose directory is `warm` or `builder` adds to its `gate.log` line one token for each compile
longer than `SPIRA_GATE_REBUILD_EXPLAIN_SECS`: each `tools` and `build` phase (the base trial's with their
`base-` prefix), and the compile inside a fence step that prints a `gate-compile` line (`spawn-tally`).

    rebuilt_<phase>=<secs>s;<reason>=<package>,<package>;<reason>=<package>

A phase that ran more than once is numbered (`rebuilt_build_2=`). `<reason>` is cargo's own, from the `Dirty`
line of a verbose build with spaces written as `_`: a changed file, a rebuilt dependency, a changed
environment variable, flags or feature list. `cargo_named_no_reason` lists packages cargo compiled without
giving one, which it does for a unit it has no earlier build of in that directory, as when two builds ask for
different features or flags. `cargo_named_no_unit` is a long compile that rebuilt nothing cargo named. The
gate-run row carries the same tokens, space separated, as `rebuilt`. A `cold` gate's line has none.

With `--release-bins`, a PASS is followed by a release build of the whole workspace in the worktree, and the
gate prints the `queue land-local … --worktree` command that ships it. The worktree holds the judged tree, so
the landing's tree check accepts it. A failed build empties `target/release`, so binaries of an older tree
cannot be shipped from it. The verdict is unchanged either way.

### Clocks

A step with a limit of its own prints `gate-own-clock begin` and `gate-own-clock end` around the part that limit bounds. Between them neither the cap, the deadline nor the stall watch runs; the seconds are logged as their own phase, `gate-own:<s>` (`base-gate-own`), and `SPIRA_GATE_TIMEOUT` still bounds the whole command. One step does this: `round-image-preflight`, the round image's setup, which the branch's gate runs to its end under `SPIRA_PREFLIGHT_TIMEOUT` (the round runs it too).

`SPIRA_GATE_DEADLINE` is the tests' clock. The `tools`, `fences`, `build` and `publish` phases, and the same
phases of the base trial, are not charged to it; every other phase is, including the rerun of red tests, except the seconds cargo spends compiling inside the unit `test` phase (its `Finished ... in` lines): the deadline's clock does not run while it compiles, and those seconds are left out of `test_clock=` and `unit_run_secs=`. The compile stays in `phases=` as `test-build:<s>` and in `test_recompiled=1` (a `Finished` line with no `Compiling` line before it is cargo waiting on the host over a fresh build: off the clock too, but counted in neither), and is bounded by `SPIRA_GATE_BUILD_STALL` and `SPIRA_GATE_TIMEOUT` alone. The alert in `spira/metrics/grafana/provisioning/alerting/gate-recompile.yaml` reports it from `test_recompiled`. A charged phase runs under the smaller of `SPIRA_GATE_TIMEOUT` and what is left of
the deadline, and the phase that runs the whole gate command (`gate`, `base-gate`) is also capped at `SPIRA_GATE_BUDGET`. That phase is charged for what is not compiling: from cargo's `Compiling` or `Checking` line for a unit until its `Finished` line (or the step's end, or `could not compile`) neither the cap nor the deadline runs, and those seconds are logged as their own phase, `gate-build:<s>` (`base-gate-build`). A step must therefore let cargo's status lines through: no `-q`, and no stderr held in a file. A phase
killed at either limit is `NO_VERDICT` with `reason=deadline` or `reason=phase-cap`, naming the phase, except
the test phase of a unit composition cut at the deadline: it answers on the tests that finished, red if any failed,
else a pass whose verdict and gate.log line (`left_to_round=`) name the selected crates, each with the
seconds of its tests that did finish, as left to the round (no crate's tests are known complete); a cut with no test finished stays `NO_VERDICT`. A `NO_VERDICT` that ends the gate command partway names the step it was in and the time in each step. A gate phase ended because compiling used up `SPIRA_GATE_TIMEOUT`, with neither clock spent, is `reason=timeout`. The seconds charged appear in the log as `test_clock=`.

Compilation has no clock. An uncharged phase, and a compile inside a charged one, is watched instead: when it prints no compiler output and its
process group gains no CPU time for `SPIRA_GATE_BUILD_STALL` seconds it is ended as
`NO_VERDICT reason=build-stall`. A build that keeps making progress is bounded only by `SPIRA_GATE_TIMEOUT`.

### Admission

Every gate takes one host-wide slot before it locks its worktree. The pool size is read again on every pass
of the wait, one pass a second: first `certify_par` from the configuration document, then the
`SPIRA_CERTIFY_PAR` the process started with, then the smaller of a quarter of the cores and one slot per
400 MiB of available memory, at least one. A size raised in the document therefore admits a gate that is
already waiting. A waiting gate prints who holds the pool at once and every 60 seconds, and prints how long it
waited when admitted. The wait for a slot and the wait for the worktree lock are each bounded by
`SPIRA_GATE_LOCK_WAIT` (four times `SPIRA_GATE_TIMEOUT` when unset), and the `waited=` field of the log is
their sum.

A slot decides how many gates run, never how fast one runs: the build and test phases use all of the host's
cores whatever the pool size. No lock descriptor is inherited by the commands a trial starts.

### Whose red it is

A unit trial whose test phase is red, with failing tests named, first runs those tests once more on the same
tree, before the landing ref is checked out, whatever else is red in the run. The rerun selects every target
kind the test phase ran (`--tests`). This is one discriminating run, not a retry, and
it is charged to the deadline. Each failing test is then one of:

| Result | Meaning | Consequence |
|---|---|---|
| flip | Red, then green. | The test is disabled in the test registry against its fix bead; the verdict stands without it. |
| slow-kill | Killed at its deadline, then green. | The host's load, not the test: no bead, no registry row, not counted against the cap. Two or more in one run are reported as a host stall. |
| red twice | Red both times. | The branch's red. |
| not rerun | Neither result seen. | Treated as red. |

A flipped test has one open fix bead, whichever path saw the flip (`gate::flip::fix_item`): the open one
named by its latest registry row, or recorded on the bead as `flip_test`, is reused, and a new one is filed
only when there is none.

One gate records at most three flips, in the order the tests first failed. A flip past the third is held back:
it gets no bead and no row, and the item fails as `branch-red` whatever the landing ref shows, because that
many flips is the host and no base comparison can clear a test that passed its rerun. The one exception: when the
judge was asked, ruled `host` every time, and nothing else about the tests is the branch's, the held flips share that
ruling and the run is `NO_VERDICT reason=host`: nobody is charged and the tip is gated again. A flip whose fix bead
cannot be filed or whose registry row cannot be written is `NO_VERDICT reason=flip-unrecorded`; a flip is
never passed without its record. A flipped test with no test id cannot hold a row and stays the branch's red.
When every failing test flipped and none was held back, the tests are settled: the verdict is PASS when
nothing else is red, and otherwise it is decided by what remains. With something else red, a rerun that is cut or
a flip that cannot be recorded does not hide it: a red of the branch's own still fails the gate, and
anything else is the `NO_VERDICT` the tests gave.

Remaining reds go to the base trial. It checks the pinned landing commit out into the same worktree and runs
the landing ref's own definition with its own tools, but only its fences: neither a unit nor a suites
composition repeats the branch's tests there. A repository gated through testenv runs the landing ref's
declared tiers instead. Each red unit is then judged against the base on that unit:

- Every red unit of the branch is also red on the landing ref: `PASS`, with those units listed as inherited
  and not judged. A red that names no unit and is red on the landing ref too is `BASE_FAIL reason=base-red`.
- A fence the landing ref passes: `FAIL reason=branch-red`.
- The base trial runs no unit test, so a verdict never charges a test to the branch on the landing ref's
  fences: it says what the test's rerun showed, and what the judge ruled. A test the rerun did not clear is
  still the branch's red while the landing ref's fences pass, or are red only on named fence steps (listed as
  inherited), with one exception: when every failing test also failed on at least two other beads with
  disjoint diffs in the last seven days, the gate asks its judge (`spira/runes/gate-judge.md`, bounded by
  `SPIRA_GATE_JUDGE_DEADLINE_SECS`). A judge asks for a rerun by one `cat` of a FIFO the gate serves,
  which returns when the rerun ends; at the deadline the whole session is killed, that call with it. Its reruns build and run only the targets the failing tests were
  red in. The match only decides that the judge is asked. `branch`, or no
  verdict, is `FAIL reason=branch-red`; `base` passes and files a base-red incident for at most three of
  the tests; `flaky` passes and disables at most three of them by registry row and fix bead. The
  verdict carries the judge's evidence. A red fence beside the tests still fails the gate after either.
- A test red (or killed at the slow timeout) that passes on the gate's rerun of the same tree is put to the
  gate judge (`spira/runes/gate-flip-judge.md`, same deadline), handed both runs, the branch's diff, the
  test's registry history and reruns on the branch and base trees. Each of those reruns builds and runs only the
  target nextest named the test under; a libtest red names none and is rerun as the gate reran it. `test` disables it by registry row and
  fix bead; `host` writes neither and the verdict carries the evidence; `branch`, no verdict, or more than
  three such tests is `FAIL reason=branch-red`. A green rerun alone never passes a branch, with one exception:
  a test whose package the branch's changed files cannot reach in the merged tree's build graph (the round's
  `PackageGraph::reach`, `NotReach`) and that passes the rerun is settled as `unreached`, with no judge and no
  row. Its open fix item is reused, else one is filed carrying "## The reach reading", and it counts toward the
  cap of three. A `Reaches` or `CannotTell` reading takes the judge path. A test with no test id is not put to
  the judge.
- Either judge's rerun on the landing ref's tree first builds, from that tree, the programs the judged crates
  declare in `test-bins` there, and the nextest wrapper's package; the branch's copies are put back after,
  so a rerun on the branch's tree runs what the build phase built.
- A test killed at the slow timeout whose rerun passes in under a tenth of the time it was killed at is
  the gate host's load, not the test's: no judge, no row, no bead, and the verdict says so (`/load` in
  the meter's reruns). A flip bead's `First run:` line is the test's terminal status, never `SLOW`.
- The base trial could not run or could not judge (a definition that does not read, tools that cannot be
  attributed, a timeout): `NO_VERDICT reason=base-untestable`, with the tail of the base side's output. A red
  is never charged to the branch on a base that did not look.
- Base reds that are all timeouts are `NO_VERDICT reason=base-timeout`.

### Certificates

Every PASS, including a cached one, writes the tree certificate for the merged tree it judged. The certificate
is keyed by repository and tree alone, unlike the verdict key, so a change to the gate program does not make
an earlier pass of the same content stop counting; the harness hash is recorded in it, not matched. A PASS
that never reached the merge certifies nothing.

### Fences and confinement

A fence is a step that checks a property of the tree without running tests. Every fence must print
`fence: <name> checked <n> <unit>` with `n` greater than zero; a fence that prints nothing or checks nothing
makes the run `NO_VERDICT reason=fence-silent`, so a fence that silently stopped matching cannot pass. A
fence that cannot check exits non-zero and names what is missing. The list of fences the gate expects is read
from the command that actually ran, not configured beside it: each `bash <dir>/<name>.sh` step is the fence
`<name>`, the step that runs `$SPIRA_LINT_BIN` is `spira-lint` plus the lint rules that print a line of
their own (`LINT_RULE_FENCES` in `fence.rs`), and the step that runs `$SPIRA_GUARD_BIN` is `lifecycle-guard`.
The check is made only after the command exits 0; a fence that failed is an ordinary red. A PASS message
carries `gate: fences checked: <name>=<n> <unit>, …`.

With `SPIRA_GATE_CPU_QUOTA` set (a percentage, where 400 means four cores), the gate re-executes itself
inside a transient systemd scope carrying that CPU quota before it takes any lock. A quota that is set but
cannot be applied is a refusal, never an unconfined run.

### Alert drills

Every provisioned Grafana rule has a drill, `spira/metrics/alert-drills/<uid>.toml`: the readings
that drive it to fire, as `samples = [{ series, value, age }]` (age in seconds before the write),
or `store = "unreachable"` for a rule that fires when the store cannot be read. A new rule brings
files of its own and edits none:

- its rule, in a file of `spira/metrics/grafana/provisioning/alerting/`;
- its drill, `spira/metrics/alert-drills/<uid>.toml`;
- its notification route, `spira/metrics/alert-routes/<uid>.yaml`: a list of routes, each matching
  `spira_rule` = the uid, which the `alert-routes` crate assembles ahead of the root policy's own
  routes in `policies.yaml` into the one tree Grafana loads (`gate alert-routes` writes it for the
  production launcher and `grafana-load.sh`; the drill assembles it in process);
- its install drill case, facts and emitters, `install/tests/it/rules/<case>.rs`: which labels its
  route groups by, its repeat, whether it is a runbook rule, the function that drives its install
  drill and the directories that emit the series it reads. `install/build.rs` finds the file by
  directory.

`spira/grafana-load.sh` runs `gate alert-drill` when a diff touches an alerting file, a route, a
drill, the script, `gate/src/alert_drill.rs` or `gate/src/run_guard.rs`; nothing at activation, smoke or rollback does. A
changed rule file, drill or route file drills its rules. So does a changed notification path: the contact point a rule
reaches, that point's definition and the settings of the policy that matches its labels, compared
with where the branch forked. A routing change that moves no path drills nothing; the script or the
drill's source drills every rule.

Rules share a VictoriaMetrics and a Grafana only when no drill's series names a metric another
rule's query reads, so one drill's readings cannot fire another's rule; an unreachable-store drill
is always alone. Six such stacks run at a time. The two containers share a network namespace with no
network and publish nothing. Every contact point points at a stand-in receiver inside it. The tree's
provisioning is unchanged but for the group evaluation interval, 1 s, each rule's `for`, held for as
many of those evaluations as it spans of the tree's, and a `group_wait` under a minute, 1 s. Grafana's
own clocks are set to match: it evaluates and takes up provisioned routes every second. Each container also ends and removes
itself some minutes past the drill's cutoff.

A run of `grafana-load.sh` killed without a chance to clean up leaves no container either: `gate
run-guard watch` waits on the run's pidfd and removes the load's and the drill's containers when it
ends. It runs in a systemd user scope of its own, so ending the run's unit does not end it (a host
with no user manager keeps it in a process group of its own, which survives a kill of the run alone).
Every container `run` goes through `gate run-guard client`, which holds a lock the watch waits for
and refuses once the run is over. What it cannot remove it names in `$SPIRA_RUN/run-guard.log`.

A rule passes when its firing notification reaches the contact point its `notification_settings` names, or the root policy's for
a rule with none. A `DatasourceError` notification passes only an unreachable-store drill. That
drill keeps listening for `--drill-quiet` (20 s) after its rule fires, and any other notification,
on any route, is a red: a store outage is one alarm. Silence
at `--drill-timeout` (120 s), or no drill, is a red naming the rule. A rule that sent its alerts and whose post was lost is drilled again on a fresh stack; lost there
too, it passes, printed as `fired, its post was lost` with the stand-in's and Grafana's errors. A receiver that does not answer
a probe, or a container that does not start or ends by itself, is exit 75.

## How it fails

A `FAIL` with no evidence attached is rewritten to `NO_VERDICT reason=no-evidence:<reason>`, so a caller
never sees an unexplained failure. The common reasons:

| Reason | Verdict | Trigger and what clears it |
|---|---|---|
| `no-rebase` | FAIL | The branch conflicts with the landing ref and the round's rules cannot settle it. Rebase the branch. |
| `syntax`, `beads-data`, `foreign-harness`, `phantom-bead-id` | FAIL | A cheap diff check refused. Fix the named file or commit. |
| `gate-definition` / `base-gate-definition` | FAIL / BASE_FAIL | The definition does not parse, has no step, was deleted by the branch, or names a `bash` file its tree does not carry. FAIL when the landing ref's own definition is sound: fix it on the branch. BASE_FAIL when the landing ref's is broken too. |
| `branch-red` | FAIL | A fence or test is red on the merged tree and not on the landing ref, or a flip was held back by the cap. |
| `base-red` | BASE_FAIL | The landing ref is red by itself. Fix the landing ref. |
| `no-repo-map-file`, `no-repo-map`, `release-unset`, `no-base`, `no-diff`, `config`, `deny-list`, `target-cap-unset`, `lib-unavailable` | NO_VERDICT | A required input is missing or unreadable. |
| `certifies-nothing` | NO_VERDICT | The repository declares test tiers and its gate would run none of them, so a syntax-only pass would certify nothing. Declare a `ci_entry` or add `gate.steps`. |
| `cmd-missing-file` | NO_VERDICT | A gate column names a `bash` file the landing ref lacks. A configuration error, not a branch fault. |
| `merge-failed` | NO_VERDICT | The merge could not be computed or recorded; the gate does not judge the branch alone. |
| `missing-exclude`, `missing-skew`, `skew-init-fault`, `commit-cite-fault` | NO_VERDICT | A cheap check could not run (its program is not on `PATH`, or the store did not answer). |
| `admission-timeout`, `lock-timeout`, `queue`, `cache-wait` | NO_VERDICT | The gate waited too long for a slot, its worktree or a shared cache. Retry. |
| `build-stall`, `timeout`, `deadline`, `phase-cap`, `budget` | NO_VERDICT | A phase stopped making progress or ran past its limit. `timeout` is `SPIRA_GATE_TIMEOUT`; raise it for a build that is slow but progressing. |
| `no-build-cache`, `scratch-short`, `target-vanished`, `build-cache-fault`, `harness-fault`, `tools-unattributed`, `tree-unidentified`, `tmpdir-unusable`, `no-lockfile` | NO_VERDICT | The build tree or tooling failed underneath the trial. |
| `fence-silent`, `summary-mismatch` | NO_VERDICT | A positive control is missing: something that should have reported did not. |
| `flip-unrecorded` | NO_VERDICT | A test flipped and its fix bead or registry row could not be written. |
| `machine-fault` | NO_VERDICT | The state-machine record refused a move or could not be written. |
| `base-timeout`, `base-untestable` | NO_VERDICT | The base trial could not settle whose red it is. |
| `cgroup-unavailable` | NO_VERDICT, exit 1 | The CPU-quota scope could not be created. |
| `died` | NO_VERDICT | The gate was signalled while waiting or during a phase. |
| `cancelled` | NO_VERDICT | `gate cancel` was honoured. |
| `host` | NO_VERDICT | The gate judge ruled the host caused every red test it was asked about, and the flip cap kept others from it. The tip is gated again. |
| `host-round` | NO_VERDICT | The gate-worker cancelled the run because a round took the host. Nothing is recorded in the lifecycle and the job is queued again. |
| `exit-101` | NO_VERDICT | The gate panicked. |

A replayed red says how it clears: the tree is judged again when the landing ref moves, since the key
carries the merged tree, when an outside input changes, or once the red is absolved through the landing
queue.

### Outside inputs

A step that judges from something the key does not hold prints
`gate-input<TAB><sha256><TAB><program><TAB><arg>...`: the program, found on the gate's `PATH`, that reads it
again, and the hash of its stdout (trailing newlines stripped) as the step saw it. A kept red, a kept PASS
and a kept fences pass each record these, and are used only while every such command exits 0 with the same
answer; otherwise the tree is judged again. A step that prints none is repeated on its key alone, and tree
certificates do not read these lines.

Every run prints `gate: STARTED=<epoch seconds>` (a replay prints the judging run's), and the red it records
carries it. A tip whose red was absolved takes no red from a run that started no later: the certify answers
`refused` with cause `withdrawn`, and that red is not cached.

## How it is tested

Unit tests live beside the modules and in `src/tests`. The engine reaches the outside world only through the
`World` trait in `ports.rs`; unit tests drive it with a recording fake that scripts git answers, command exit
codes and file contents, and assert on the verdict, the reason and the sequence of calls. Two integration
tests, enabled by the `integration` feature, run against real git repositories: `tests/input_trees.rs` and
`tests/spira_scripts.rs`. The crate declares `testenv` as a test binary it needs. `real.rs`, the production implementation of `World`
(git, helper scripts, locks, the filesystem), is what those integration tests exercise. Behaviour that depends on a
real container run, on systemd scopes and on a loaded host is not covered by the unit tier.
