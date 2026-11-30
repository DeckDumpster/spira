# forge

`forge` is the single seam between the harness and the code-hosting service, which the harness calls the
forge. Every question asked of the forge and every change made there (pull requests, CI runs, branch
protection, repository variables) goes through this crate, which runs the `gh` command-line client. One
seam means one place for the rules that keep the harness honest about a remote system: believe a change only
after reading it back, never open a second pull request, count every call. It is a library and a program.
[`queue`](../queue/README.md), [`landing-pass`](../landing-pass/README.md), [`hel`](../hel/README.md),
[`broker`](../broker/README.md) and the runtime's tasks use it. See
[rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The program is `forge <verb> <repo-dir> [args]`. With no arguments or an unknown verb it exits 1; a refused
action exits 2.

| Verbs | Subject |
|---|---|
| `pr-create` (body on stdin), `pr-preflight`, `pr-number`, `pr-state`, `pr-mergeability`, `pr-checks`, `pr-merge-commit`, `pr-red`, `pr-close`, `pr-comment` | one pull request |
| `pr-list-queue`, `pr-list-open`, `pr-list-mine` | listings |
| `pr-automerge`, `pr-arm-queue` | arm a pull request to merge when its checks pass |
| `check-status`, `batch-ci-status`, `fail-lines` | the verdict of CI on a commit or batch |
| `run-id`, `runs-for-branch`, `runs-queue-branches`, `runs-active`, `queued-since`, `run-metadata` | CI runs |
| `run-cancel`, `force-cancel`, `workflow-rerun [--flip] [--wait-cancel SECS]`, `dispatch` | act on CI runs |
| `stranded-runners [--min-age SECS]` | runners that are registered and idle past an age |
| `variable-set` (value on stdin) | a repository variable |
| `branch-protect`, `branch-protection-status` | branch protection |

`check-status` prints one word, sometimes with detail:

| Output | Meaning |
|---|---|
| `pending` | not decided yet |
| `green` | every required check passed |
| a red form naming the checks | at least one required check failed |
| `provision_fault` | CI could not start its runner |
| `capacity: <marker>` | CI was refused capacity |
| `missing-workflow: <name>` | the expected workflow produced no run for this commit |

Library entry points: `forge::client::{call, run, dispatch}` with the `Forge` trait and `Reply`;
`forge::spend` for the call counter; `forge::zipread` for reading a batch's results artifact;
`forge::fork_scan::scan`, the fork fence other crates' tests use to assert they start no undeclared
process; `forge::time::epoch`; `forge::diag`.

`SPIRA_FORGE` names the program to use. The value `forge` means this crate, called in process. Any other
value is run as a child program with the same verbs, which is how tests substitute a fixture.

Config keys: `SPIRA_GH` (the client program; `gh` when empty), `SPIRA_FORGE_WORKFLOW`,
`SPIRA_FORGE_WORKFLOWS` (a `name=Workflow` table per repository), `SPIRA_STRANDED_RUNNER_MIN_AGE`,
`SPIRA_QUEUE_ACTIONS_APP_ID`. From the environment: `GH_TIMEOUT` (120 seconds by default).

It emits the metric `spira_gh_api_calls`, labelled by caller.

## State it owns

None on disk. In memory it keeps `Finished`, a cache of at most 64 answers about completed CI runs, keyed
by run and attempt. A completed attempt cannot change, so its answer is safe to reuse for the life of the
process.

## How it works

Each verb is a function in `cmds.rs` over two ports: `Gh`, which runs one client command, and `Proc`, for
the few other programs it needs. `RealGh` runs `timeout <GH_TIMEOUT> <client> <args>`, so no call can hang
its caller. `client::route_of` decides, per call, whether the verb runs in process or as the configured
stand-in.

The rules the verbs hold:

- One open pull request per repository from this installation. `pr-preflight` refuses when one exists, and
  also refuses when the listing cannot be read, since an unreadable listing is not an empty one.
- A write is believed only when read back. `pr-automerge` arms the merge and then reads the pull request;
  it reports success only if the forge shows the merge armed.
- A decided run is not rerun on an unchanged tree. `workflow-rerun` refuses, except with `--flip`, which
  allows one rerun to tell a flaky red from a real one.
- Credentials are redacted from any log excerpt before it is printed.
- Every client call is counted through `spend` under the caller's name, so the shared API budget can be
  attributed.

`zipread` reads the results artifact of a batch's CI run without unpacking it to disk.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| exit 1, unknown command | a verb this program does not have | fix the call |
| exit 2 from `pr-preflight` | a pull request is already open, or the listing was unreadable | settle the open one; retry when the forge answers |
| exit 2 from `workflow-rerun` | the run is decided and the tree is unchanged | push a change, or use `--flip` once |
| `pr-automerge` reports failure after arming | the read-back did not show the merge armed | the caller retries on its next pass |
| a call ends at the timeout | the forge or the network is slow | raise `GH_TIMEOUT`, or wait |
| `missing-workflow: <name>` | the commit has runs, but none of the expected workflow | check `SPIRA_FORGE_WORKFLOWS` for the repository |
| `capacity:` or `provision_fault` | CI could not get a runner | the queue backs off and reruns within its retry limit |

An authentication failure surfaces as the client's own message on stderr with exit 1.

## How it is tested

`src/tests.rs` covers every verb with fakes for `Gh` and `Proc` that return canned client output and record
the arguments. The verb table's routing is tested separately. No test calls the real forge; the stand-in
program route is exercised by other crates' fixtures.
