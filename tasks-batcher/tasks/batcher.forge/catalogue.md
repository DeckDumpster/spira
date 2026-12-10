### `batcher.forge` (a)

**Trigger:** 30 s; early wake on the same prefixes; `work.submitted`; `queue.step.cut_wanted`; `unit.ran` of its legs

**Reads:** Per `queue` repository: the pool and the open batch

**Writes or publishes:** Arms the forge merge queue, assembles the batch, withdraws a conflicting member as `batcher.local` does, runs the corpus leg, opens the batch pull request, captures screenshots, writes the verdict record, notes left-out beads, files incidents; emits `batch.settle_wanted`

**Library:** `batcher-cut`, `batcher`; every write runs in the `worker-git` program

**On failure:** Opening refuses a moved member, foreign commits or a batch already open. Screenshots are best effort. A disabled repository or an open batch being settled leaves only the probe.
