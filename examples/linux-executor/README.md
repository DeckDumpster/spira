# linux-executor

A registered Spira executor for one Linux host, and the worked example of building one from Spira's release
packages alone. It is source in this repository and no member of its workspace: it depends on
[`spira-provider-sdk`](../../spira-provider-sdk/README.md) and, for its tests, on `spira-test-support` and
`spira-test-id`, by version only, and builds in a directory that holds nothing else of Spira.

## Interface

`linux-executor --state <dir> <verb> <request.json>`, registered as
`[executor.<name>] command = ["/path/to/linux-executor", "--state", "<dir>"]`. The verbs and their requests are the
"Executors" section of [`dwarf/README.md`](../../dwarf/README.md). The session runs in the item's own worktree.

| Verb | What it does |
|---|---|
| `ready` | `open` when `git` runs, else `unavailable <why>`. |
| `prepare` | Checks the item id, that the worktree is at `commit`, and that a directory of the session's `PATH` holds the Work toolkit's `work`; writes the placement. A refusal goes to `failure_file`. |
| `run` | Runs `prog` with the request's `adapter` through the release's `saga-adapter` (`--adapter <program>`, else the one on the executor's own `PATH`) with the request's `env` and nothing else, in the worktree; prints the session's saga on stdout and answers its exit code. TERM ends the session's tree and exits 128 plus the signal. |
| `sync` | `invalid` unless the worktree is on `branch`; else the branch's tip. The session's commits are already on the branch, being made in the repository's own worktree. |
| `tip` | The branch tip recorded when the invocation ended; exit 3 until then. |
| `procs` | The processes of the session's group as JSON lines. |
| `compiling` | Exit 0 while a mark in `compile_marks` belongs to a running process. |
| `stop` | Ends the session tree. |
| `status` | `ended` once the invocation wrote its end or its process is gone; `running` otherwise. |

It makes no box, so `prepare` refuses a request that carries `box`.

## State it owns

One directory per attempt under `<state>/attempts/`: `runner` and `session` (a pid and its start time), `tip`,
`started` and `ended`. Nothing else.

## How it fails

A verb it does not know exits 2. A verb that cannot answer prints why on stderr and exits 3; `prepare` also writes
the reason to `failure_file`.

## Building

`build.sh <package-dir> [<target-dir>]` checks each file of `<package-dir>` against `spira-pins`
(`<name> <version> <sha256>`), unpacks it under `vendor/`, then builds and tests. Moving to a compatible release
changes `spira-pins` only. `spira/release-files.sh executor` runs it in an empty directory, the way every release's
acceptance does, and the smoke then lands an item through the built executor.
