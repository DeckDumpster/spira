# gate-worker

`gate-worker` holds two readings the draining of gate jobs depends on. The landing pass decides which
branches need a verdict before they can join a round; it does not run gates itself, because a gate takes
minutes and the pass must stay quick. It queues a job per branch, the runtime task `gate.worker` runs the
[`gate`](../gate/README.md) for each job, and the verdict is filed where the next pass will read it. The
crate builds no program. See [Gates and tests](../docs/components/gates-and-tests.md),
[Rounds and landing](../docs/components/rounds-and-landing.md) and
[Runtime tasks](../docs/components/runtime-tasks.md).

## Interface

| Item | What it does |
|---|---|
| `classify(rc, out)` | Turns a gate's exit status and output into a verdict. |
| `lock_wait(timeout, explicit)` | How long a gate may wait for its worktree lock: the larger of the configured wait and twice the gate timeout. |

The task runs every 30 seconds and is also woken by the `gate.queued` event that the landing task emits when
it queues a job. It runs up to `SPIRA_CERTIFY_PAR` gates at once, one per slot.

## State it owns

None. The queue under `<run>/gate-worker/` (`inbox`, `claimed/<slot>`, `done`) belongs to the landing
pass's queue code (`landing_pass::gateq`), which defines the format; the task moves jobs through it.

## How it works

The gate's exit status is the verdict, but only a status the gate itself chooses is trusted. Status 126 or
127 becomes `NO_VERDICT reason=gate-not-found`, death by signal or timeout becomes `gate-killed`, and any
other unexpected status becomes `gate-did-not-start`. None of these is ever read as a failure of the branch.

## How it fails

A gate that cannot be started, or is killed, yields `NO_VERDICT`; the landing pass queues the branch again.

## How it is tested

`src/tests.rs` covers the classification of each exit status and the lock wait. The queue is tested in
`landing-pass` and the task in `spira-runtime/tests/it/task_a_gate_worker.rs`.
