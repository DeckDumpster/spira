### `batcher.forge` (a)

**Trigger:** 30 s; early wake on the same prefixes and on `PullRequest` deliveries; `work.submitted`; `queue.step.cut_wanted`; the answers to its requests

**Reads:** Declared store reads the scheduler makes under the task's name: the SUBMITTED and CERTIFIED rows (handed to the observe), every repository's open rounds (its open batch, also read before an open is asked for) and the effects asked for and not answered. The observe request reads the rest per `queue` repository: the pool's tips and gates, the base, files

**Writes or publishes:** Arms the forge merge queue, assembles the batch, withdraws a conflicting member as `batcher.local` does, opens the batch pull request, captures screenshots, writes the verdict record, notes left-out beads, files incidents; emits `batch.settle_wanted`

**Library:** `deciders::batcher_forge` (the decision); `batcher-cut`, `batcher` (the reads and writes it asks for); every write runs in the `worker-git` program

**On failure:** An open is not asked for while the store holds the round's batch: it is adopted once it has a PR. The open answers the members that moved since the round was built and opens nothing; the decider writes the red verdict for that, for foreign commits and for any other refusal. Screenshots are best effort. A disabled repository or an open batch being settled leaves only the probe. A failed request or observe is looked at again at the next wake.
