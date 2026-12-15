### `gate.worker` (a)

**Trigger:** A gate job (`gate/+/+`), a bead's state message (`bead/+/state`), a ref move, the gate queue, admission and round directories, the leg directories, the host round slot file and the repository map; the end of a gate unit it started (`unit.ran`); and `gate.worker.tick` at least 30 s apart

**Reads:** The local gate queue and the admission slots (`gate.worker.observe` of `worker-git`)

**Writes or publishes:** Claims a job, starts the gate as a transient unit, keeps the newest output files, files the verdict (`complete`), discards a job it should not hold, withdraws the gate of a bead sent back from `SUBMITTED` to `REWORK` (`gate.worker.withdraw`: its queued job is dropped, its running gate is cancelled), recovers a slot after a restart, returns a claimed file its slot does not hold to the inbox (`gate.worker.return`), and, while a host round is open, cancels each running gate that is not express, gate-owned or off-host (`gate.worker.cancel`)

**Library:** `deciders` (the decision and the messages to the program); `worker-git` (the queue, tip and verdict work); `worker-host` (`unit.start`)

**On failure:** Each slot is single-flight. A job already claimed is refused. A slot whose leg was lost is recovered by `gate.worker.recover`. A failed or timed-out request is looked at again at the next wake.
