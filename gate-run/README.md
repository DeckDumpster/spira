# gate-run

`gate-run` starts the certification gate as a detached process and lets a caller poll for its verdict. It
exists because a gate can run for many minutes while the callers that want its answer, a dwarf's tool call
for example, are cut off after a much shorter time. The caller invokes `gate-run` repeatedly; the first call
starts the gate and later calls report on it. It runs the [`gate`](../gate/README.md) and calls git to
identify what is being judged. See [Gates and tests](../docs/components/gates-and-tests.md).

## Interface

One program:

| Invocation | What it does |
|---|---|
| `gate-run [--home <dir>] <branch> [repo-name]` | Start the gate if none is running for this tree, then wait for it up to the poll limit. |
| `gate-run --status <branch> [repo-name]` | Report on the gate without starting or waiting. |
| `gate-run --exec <branch> [repo-name]` | Internal: the detached child that runs the gate and records its exit code. |

| Exit | Meaning |
|---|---|
| 0 | The gate passed. |
| 1 | The gate failed, or the arguments or repository were unusable. |
| 2 | A gate is still running (under `--status`, including one this program did not start). Call again. |
| 3 | `--status` only: no gate is running for this branch and none has finished. |
| 4 | `--status` only: a verdict is recorded, but for a different tree than the branch now has. |
| 5 | The gate process died without recording a verdict. |

Every line it prints starts with `gate-run:`. A pass prints
`gate-run: PASSED <branch> in <repo> after <n>s`, the key, a line
`gate-run: gate PASS covered suites: <list>` and the last five lines of the gate's output. A failure prints
`gate-run: FAILED …` with the gate's exit code, the key and the gate's whole output; the gate's own exit code
is in that line, and `gate-run` itself exits 1 for every recorded non-zero result. A caller that needs to tell
"the branch is red" from "the gate could not judge" reads the gate's `VERDICT=` line in that output.

The config keys `SPIRA_GATE_POLL` (how long one call waits) and `SPIRA_GATE_TICK` (the polling interval),
both in seconds, are read through `spira-config`; a waiting call that cannot read them exits 1 naming the key,
before it stops or starts a run. With no `repo-name` it uses the harness's home repository.
The dwarf's teardown calls `--status`, through the wrapper script `gate-run.sh`, to learn whether a gate is
still running for its branch, and the dwarf counts a change to the `rc`, `out` or `started` file as progress.

## State it owns

One directory per branch, `<run>/gate-run/<slug>/`, where the slug is `<repo>.<branch>` with unsafe characters
replaced by `_`:

| File | Content |
|---|---|
| `pid` | Process id of the detached child, written first by the child. |
| `rc` | The gate's exit code, written last and by rename, so its presence means the run is complete. |
| `out` | The gate's combined standard output and error. |
| `key` | `<branch tip> <landing-ref commit>`: what the gate was started for. Written by the starting call before it spawns the child. The second field is `-` when the landing ref does not resolve. |
| `started` | Start time in epoch seconds, written by the starting call. |
| `suites` | What the gate printed after `gate: gate PASS covered suites: `, or `-` when it printed no such line. |

## How it works

A call computes the key for the branch as it stands now, before it reads anything. A recorded key that
differs, character for character, means the earlier run judged a different tree: a rebase, a new commit on
the branch and a landing ref that moved all change the key, so a verdict about another tree is never returned
as an answer about this one. A waiting call stops such a run and starts a new one. `--status` changes nothing:
it reports a finished one as exit 4 and a running one as exit 2 with the note
`(started for an earlier commit)`.

A verdict already recorded for the current key is reported again, pass or fail, without running the gate; it
is replaced only when the key changes. If no gate is running and no verdict is recorded, a waiting call
writes `key`, `started` and an empty `out`,
spawns `gate-run --exec` detached from its own session (through `setsid` when available), and waits up to
five seconds for the child to appear. Stopping a run sends a termination signal to the recorded process, and
to its process group when it leads one, then removes the state directory.

The child runs the gate through its wrapper script `gate.sh`, found on `PATH`, sends its output to `out`, and
writes `suites` and then the exit code to `rc`. The parent polls every tick until `rc` appears, the child is
no longer alive, or the poll limit passes. A gate counts as alive when the pid file names a process whose
command line contains `gate-run`; the directory or the pid file alone never counts, so a stale or recycled
pid does not read as a running gate.

`--status`, once it has found neither a managed run nor a finished one, also scans the process table for a
`gate.sh` whose arguments name this branch. It reports one as still running (exit 2) and says that its
verdict reaches nobody, because no state directory records it. The branch is matched with a leading space,
so a branch whose name is a suffix of another's does not match. A waiting call makes no such scan.

## How it fails

- An unknown repo name: exit 1, `the repository map has no entry for '<name>'`. The program does not guess a
  checkout.
- A branch that does not resolve to a commit: exit 1, `<repo> has no branch '<branch>'`.
- An unknown option or a missing branch: exit 1 with a usage line. No harness directory: exit 2.
- The child's process is gone and no `rc` exists: exit 5, never a pass and never "still running". The last 20
  lines of `out` are printed on standard error. A waiting call then removes the state directory, so the next
  call starts a new gate; `--status` leaves it in place.
- A waiting call that finds a state directory with neither a live process nor an `rc` says the previous run
  is gone and starts a new one.
- The poll limit passes: exit 2. This is not a failure; call again.
- A stale verdict (exit 4) clears when the gate is run again for the current tree.

## How it is tested

Unit tests in `src/tests.rs` exercise the pure functions of `engine.rs` on hand-built snapshots of the state
directory and the process table: the slug, key staleness, liveness, the unmanaged-gate match, which process
a stop may signal, each `--status` outcome and the exact text and exit code of every message. The flows in
`main.rs` (the stale-key restart, the poll loop), the real detached spawn and the session handling are not
covered by unit tests.
