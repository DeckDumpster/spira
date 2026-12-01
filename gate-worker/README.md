# gate-worker

`gate-worker` holds the logic for draining the queue of gate jobs that the landing pass produces. The landing
pass decides which branches need a verdict before they can join a round; it does not run gates itself,
because a gate takes minutes and the pass must stay quick. It queues a job per branch, something runs the
[`gate`](../gate/README.md) for each job, and the verdict is filed where the next pass will read it. In a
running installation that something is the runtime task `gate.worker`, which links this crate's library. The
crate also builds a standalone program that drains the same queue with its own processes; no unit or task
starts it. See [Gates and tests](../docs/components/gates-and-tests.md) and
[Rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

Library, used by the runtime task `gate.worker` (see [Runtime tasks](../docs/components/runtime-tasks.md)):

| Item | What it does |
|---|---|
| `classify(rc, out)` | Turns a gate's exit status and output into a verdict. |
| `lock_wait(timeout, explicit)` | How long a gate may wait for its worktree lock: the larger of the configured wait and twice the gate timeout. |
| `Worker` | The drain loop over the traits for the gate, the branch tips and the clock. |

The task runs every 30 seconds and is also woken by the `gate.queued` event that the landing task emits when
it queues a job. It runs up to `SPIRA_CERTIFY_PAR` gates at once, one per slot.

Program:

| Invocation | What it does |
|---|---|
| `gate-worker run` | Take the first worker slot, start helper processes for the others, and drain the queue. |
| `gate-worker run --worker` | Internal: a helper that takes one further slot and drains. |

Config keys: `SPIRA_CERTIFY_PAR`, `SPIRA_GATE_TIMEOUT`, `SPIRA_GATE_LOCK_WAIT`; the program also needs
`SPIRA_HOME`. It pushes the metric `spira_gate_worker_verdicts` and, when run as a program, publishes the
`Gate/gate` section of the desired-state document.

## State it owns

The queue is a set of directories under `<run>/gate-worker/`: `inbox` for queued jobs, `claimed/<slot>` for
the job a slot is running, and `done` for verdicts. A job is keyed by repository, branch and tip. The landing
pass's queue code defines the format and writes `inbox`; the worker moves jobs through `claimed` to `done`
and keeps the output of gates that did not pass. The program additionally holds advisory locks
`worker.lock` and `worker.lock.<n>` in the same directory, one per slot.

## How it works

A free slot picks a job. The order is fix branches first, then express jobs, then priority, then the
repository with the fewest gates already running, then age. Claiming is a rename, so two slots cannot take
the same job.

Before gating, the worker reads the branch's current tip. If the branch is gone, or has moved since the job
was queued, the job is dropped: its verdict would describe a tree nobody wants judged.

Otherwise the worker runs the gate for the branch and files the verdict. The gate's exit status is the
verdict, but only a status the gate itself chooses is trusted. Status 126 or 127 becomes
`NO_VERDICT reason=gate-not-found`, death by signal or timeout becomes `gate-killed`, and any other
unexpected status becomes `gate-did-not-start`. None of these is ever read as a failure of the branch.

After filing, the slot picks again at once, so a backlog drains without waiting for the next tick. When the
scheduler restarts, each slot's claimed jobs are returned to the inbox.

## How it fails

- A gate that cannot be started, or is killed, yields `NO_VERDICT`; the landing pass queues the branch again.
- A job whose branch moved or vanished is dropped with a log line.
- A restart mid-gate loses that gate's work only; the job goes back to the inbox.
- The program exits non-zero without draining when `SPIRA_HOME` is unset or the config cannot be read, and
  exits quietly when another process already holds slot zero.

## How it is tested

`src/tests.rs` runs the `Worker` with a fake gate, fake branch tips and a fake clock, covering pick order,
the gone and moved cases, classification of each exit status and the continued drain. The runtime task has
its own tests beside its source. The program's slot locks and helper spawning are not tested.
