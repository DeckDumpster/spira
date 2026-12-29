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

The program is `forge <verb> <repo-dir> [args]`. `<repo-dir>` is a checkout path, and the client runs with
it as its working directory. With no arguments or an unknown verb it exits 1. A verb that fails or refuses
also exits 1, with these exceptions: 2 is a config key that could not be resolved or a malformed
`--wait-cancel`; 3 is `workflow-rerun` refusing a decided run; 4 is `workflow-rerun --wait-cancel` giving up
on a run that did not finish cancelling. `pr-automerge` exits 3 when it made no merge call because the pull
request's base requires no status check. `pr-state`, `pr-merge-commit`, `pr-red`, `pr-checks` and
`pr-automerge` take a pull request number or a branch name.

| Verbs | Subject |
|---|---|
| `pr-create` (body on stdin), `pr-preflight`, `pr-number`, `pr-state`, `pr-mergeability`, `pr-checks`, `pr-merge-commit`, `pr-red`, `pr-close`, `pr-comment` | one pull request |
| `pr-list-queue`, `pr-list-open`, `pr-list-mine` | listings |
| `pr-automerge`, `pr-arm-queue` | arm a pull request to merge when its checks pass, only on a base that requires a status check |
| `check-status`, `batch-ci-status`, `fail-lines` | the verdict of CI on a commit or batch |
| `run-id`, `runs-for-branch`, `runs-queue-branches`, `runs-active`, `queued-since`, `run-metadata` | CI runs |
| `run-cancel`, `force-cancel`, `workflow-rerun [--flip] [--wait-cancel SECS]`, `dispatch` | act on CI runs |
| `stranded-runners [--min-age SECS]` | runners that are registered and idle past an age |
| `variable-set` (value on stdin) | a repository variable |
| `branch-protect <base> <check>...`, `branch-protection-status` | branch protection; `branch-protect` requires each named check and refuses with none named |

`forge webhook` takes no repository. It makes the App's webhook agree with this host:

1. It reads the secret from the file `SPIRA_FORGE_HOOK_SECRET_FILE` names, or generates one there (32 random
   bytes as hex, mode 600) when the file is missing or empty. It never prints the secret.
2. It sets the App's webhook URL to this host's Funnel address (`https://<tailscale name>[:port]/github`, the
   port being `SPIRA_FORGE_HOOK_FUNNEL_PORT`, omitted when 443) and the App's secret to the file's, in one
   `PATCH /app/hook/config` under the App's JWT (`SPIRA_GH_APP_ID`, `SPIRA_GH_APP_KEY`).
3. Run again, it sends nothing when the App's URL is the Funnel address and the file's secret is the one it
   last sent. GitHub masks the secret on read, so `<secret file>.sent` (mode 600) holds the secret's SHA-256 from
   the last successful send.

Neither the secret nor the JWT is in argv, a line printed or an error. The API cannot tick the App's "Active"
box or its event subscriptions: those stay on the App's settings page.

`check-status <pr> <branch>` judges the latest run of the repository's gate workflow on the branch. Its
first line is one word:

| First line | Meaning |
|---|---|
| `pending` | no run yet, the run is not completed, or no branch was given |
| `green` | the run concluded `success` |
| `red` | the run failed and its tree was tested |
| `harness_fault` | the run did not judge the tree: it was cancelled, skipped or stale, its runner was lost, its suites job was cancelled or timed out, the gate declared a fault, the results artifact disagrees with its own count, or the expected workflow does not exist in the repository |
| `provision_fault` | the run's `provision` job failed |

Detail lines follow, each with a fixed prefix:

| Line | When |
|---|---|
| `no-run: <workflow>` | the run listing succeeded and was empty |
| `missing-workflow: <workflow>` | the run listing failed because the repository has no workflow of that name |
| `head-sha: <sha>` | a run was listed; the caller compares it with the head it sealed |
| `run-url:`, `run-id:` | the run is green or red |
| `failed-step: <job> / <step>`, `step-log:`, `fail-evidence:` | red: each failed step, the tail of its log and the failing lines found in it |
| `step-log-unread: <job> / <step> (<why>)` | red: that step's log could not be read (`gh exit <code>` or `empty log`); it takes the place of the step's `step-log:` and `fail-evidence:` lines |
| `build-error:` | red with a failed `build` job: up to five compiler errors |
| `capacity: <marker>` | a provision fault whose log carries a capacity refusal |
| `runner-lost: <job>` | the runner went away under the job |
| `red-suite: <suite>`, `flaky: <suite>` | from the results artifact, or from job annotations when there is no artifact |

`batch-ci-status <branch>` prints the same facts without a verdict word: `run-id:`, `run-conclusion:`,
`run-completed-at:`, `head-sha:`, `run-url:`, `queued-since:` and the suite lines. It prints `runs: 0` alone
when the workflow has never run on the branch, and exits 1 with the client's error when the listing failed.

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
by verb, repository, workflow, branch, run and attempt. A completed attempt cannot change, so its answer is
safe to reuse for the life of the process. `check-status` and `batch-ci-status` still list the branch's
latest run on every call; only the reads behind a completed attempt are skipped. An answer with a failed
read among its sources is not kept, so it is derived again next time. In-process callers share one cache;
the `forge` program starts with an empty one on every run.

## How it works

Each verb is a function in `cmds.rs` over two ports: `Gh`, which runs one client command, and `Proc`, for
the few other programs it needs. `RealGh` runs `timeout <GH_TIMEOUT> <client> <args>`, so no call can hang
its caller. `client::route_of` decides, per call, whether the verb runs in process or as the configured
stand-in.

The crate holds no credential. It never reads a token or a key: it starts the program `SPIRA_GH` names and
that program decides who the harness is on the forge. It also reads no repository registry to find a
checkout; the caller passes the directory.

The rules the verbs hold:

- A verb that cannot tell says so and never guesses. When the client fails, times out or returns something
  unparseable, the answer is the word for "unknown", with exit 0:

  | Verb | Answer when it cannot tell |
  |---|---|
  | `check-status` | `pending` |
  | `pr-mergeability` | `UNKNOWN` |
  | `pr-state` | `unknown` |
  | `branch-protection-status` | `unprotected`, since an unreadable branch is not provably protected |
  | `runs-active` | `?`, never `0` |
  | `pr-number`, `run-id` | an empty line |
  | `pr-red` | nothing |

  `pr-list-mine`, `pr-merge-commit` and `batch-ci-status` exit 1 instead, because their callers must tell an
  unreadable answer from an empty one. So does `pr-create` when the create or the read of the new number
  fails, saying on stderr what `gh` printed, on one line with credentials blanked.
- One open pull request per repository from this installation. `pr-preflight` refuses when one exists, and
  also refuses when the listing cannot be read, since an unreadable listing is not an empty one. `pr-create`
  runs the same check first. The environment variable `QUEUE_SECOND_PR_CONSIDERED`, set to a reason, lets a
  second one open and logs the reason.
- A write is believed only when read back. `pr-automerge` arms the merge and then reads the pull request;
  it reports success only if the forge shows an auto-merge request. A pull request that merged instead is
  not armed.
- Auto-merge is armed only behind a required check. On a base with none, the forge client merges at once, so
  `pr-automerge` first reads the base's `protection/required_status_checks`. Unless that read succeeds with a
  non-empty `checks` or `contexts` list, it makes no merge call, prints
  `unprotected: <base> requires no status check — run forge branch-protect <repo-dir> <base> <check>, naming a check its CI reports` and exits 3. `pr-arm-queue`
  prints `unprotected <n>` for such a pull request and does not fail on it.
- A decided run is not rerun on an unchanged tree. A run that completed with `success`, or with `failure`
  after its tree was really tested, can only repeat its verdict, so `workflow-rerun` refuses it with exit 3
  and the reason. A run that is unfinished, or that failed without judging the tree, is rerun; one still
  queued or in progress is cancelled first, and `--wait-cancel SECS` polls until the cancel completes because
  the forge refuses to rerun an unfinished run. `--flip` also admits a `failure` whose attempt number is 1,
  which allows one rerun to tell a flaky red from a real one, and refuses any later attempt.
- `variable-set` refuses an empty name or value, and exits 1 with the client's words when the forge did not
  write the variable.
- Credentials are redacted from any log excerpt before it is printed.
- Every client call is counted through `spend` under the caller's name, so the shared API budget can be
  attributed.

`zipread` reads the results artifact of a batch's CI run. It downloads the run's `batch-results-*` zip into
a temporary directory and reads it with embedded `python3` scripts, so `python3` must be on `PATH`. The red
and flaky suites come from the verdict rows of `results.jsonl`, or from `red-suites.json` when that file is
absent. An artifact whose own red count exceeds the suites it lists is reported as truncated, and
`check-status` then answers `harness_fault` so nothing is attributed against a partial list. A run with no
artifact falls back to the failing jobs' annotations.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| exit 1, unknown command | a verb this program does not have | fix the call |
| exit 1 from `pr-preflight` or `pr-create`, with the reason logged | a pull request is already open, or the listing was unreadable | settle the open one; retry when the forge answers |
| exit 3 from `workflow-rerun` | the run is decided and the tree is unchanged | push a change, or use `--flip` once |
| exit 4 from `workflow-rerun --wait-cancel` | the run was still not completed that many seconds after the cancel | call again; `force-cancel` ends a run that ignores a cancel |
| exit 2 naming a config key | `SPIRA_FORGE_WORKFLOW`, `SPIRA_FORGE_WORKFLOWS` or another key the verb needs has no value | set the key |
| `pr-automerge` reports failure after arming | the read-back did not show the merge armed | the caller retries on its next pass |
| exit 3 from `pr-automerge` | the base requires no status check, or its protection or the pull request's base could not be read | `forge branch-protect <repo-dir> <base> <check>...`, naming the checks its CI reports (`queue protect` does the same with `gate` on a queued repository) |
| a call ends at the timeout | the forge or the network is slow | raise `GH_TIMEOUT`, or wait |
| `missing-workflow: <name>` | the repository has no workflow of the expected name | check `SPIRA_FORGE_WORKFLOWS` for the repository |
| `capacity:` or `provision_fault` | CI could not get a runner | the queue backs off and reruns within its retry limit |

The client's stderr is discarded on most calls, so an authentication failure usually shows as the "unknown"
answers above and not as a message. `branch-protect`, `variable-set` and `batch-ci-status` run the client
with stderr merged in, and carry its words.

## How it is tested

`src/tests.rs` covers every verb with fakes for `Gh` and `Proc` that return canned client output and record
the arguments. The verb table's routing is tested separately. No test calls the real forge; the stand-in
program route is exercised by other crates' fixtures.
