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
| 2 | A gate is still running (including one this program did not start). Call again. |
| 3 | No gate has been run for this branch. |
| 4 | A verdict is recorded, but for a different tree than the branch now has. |
| 5 | The gate process died without recording a verdict. |

It reads `SPIRA_GATE_POLL` (how long one call waits, default 480 seconds) and `SPIRA_GATE_TICK` (the polling
interval, default 3 seconds) from the environment.

## State it owns

One directory per branch, `<run>/gate-run/<slug>/`, where the slug is `<repo>.<branch>` with unsafe characters
replaced by `_`:

| File | Content |
|---|---|
| `pid` | Process id of the detached child. |
| `rc` | The gate's exit code, written when it finishes. |
| `out` | The gate's combined output. |
| `key` | `<branch tip> <landing-ref commit>`: what the gate was started for. |
| `started` | Start time. |
| `suites` | The suites the run named. |

## How it works

A call computes the key for the branch as it stands now. If a recorded key differs, the earlier run judged a
different tree: a running one is stopped and a new one started, and a finished one is reported as exit 4
under `--status`. If no gate is running and no verdict matches, the program spawns `gate-run --exec` detached
from its own session (through `setsid` when available) and records the pid.

The child runs the gate through its wrapper script `gate.sh`, found on `PATH`, sends its output to `out`, and writes the exit code to `rc`. The
parent polls every tick until `rc` appears or the poll limit passes. A gate counts as alive when the pid file
names a process whose command line contains `gate-run`. The program also looks for a gate on the same branch
that it did not start, and reports that as still running rather than starting a second one.

## How it fails

- No repository or an unknown repo name: exit 1 with a message.
- The child's process is gone and no `rc` exists: exit 5. The next call starts a new gate.
- The poll limit passes: exit 2. This is not a failure; call again.
- A stale verdict (exit 4) clears when the gate is run again for the current tree.

## How it is tested

Unit tests in `engine.rs` drive the engine through the traits in `ports.rs` with a fake clock, a fake
process table and an in-memory state directory, and cover each exit code and the stale-key restart. The real
detached spawn and the session handling are not covered by unit tests.
