### `gate.worker` (a)

**Trigger:** 30 s; `gate/#` jobs; `unit.ran` of a gate unit it started

**Reads:** The local gate queue and the admission slots

**Writes or publishes:** Claims a job, starts the gate as a transient unit, keeps the newest output files, files the verdict (`complete`), discards a job it should not hold, recovers a slot after a restart

**Library:** `gate-worker`, `landing-pass`; the queue, tip and hold work runs in the `worker-git` program

**On failure:** Each slot is single-flight. A job already claimed is refused. A slot whose leg was lost is recovered by `gate.worker.recover`.
