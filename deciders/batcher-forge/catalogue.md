### `batcher.forge` (a)

**Trigger:** 30 s; early wake on the same prefixes and on `PullRequest` deliveries; `work.submitted`; `queue.step.cut_wanted`; the answers to its requests

**Reads:** Declared store reads the scheduler makes under the task's name: the SUBMITTED and CERTIFIED rows (handed to the observe), every repository's open rounds (its open batch, also read before an open is asked for) and the effects asked for and not answered. The observe request reads the rest per `queue` repository: the pool's tips and gates, the base, files

**Writes or publishes:** Arms the forge merge queue, assembles the batch, withdraws a conflicting member as `batcher.local` does, opens the batch pull request, captures screenshots, writes the verdict record, notes left-out beads, sends back a member that got an open refused, mails the Concierge a refusal naming none or a failed open; raises and clears the repository's `batcher` condition; emits `batch.settle_wanted`

**Library:** `deciders::batcher_forge` (the decision); `batcher-cut`, `batcher` (the reads and writes it asks for); every write runs in the `worker-git` program

**On failure:** An open is not asked for while the store holds the round's batch: it is adopted once it has a PR. The open answers the members that moved since the round was built, or a refusal that would recur, and opens nothing; the decider writes the red verdict for those. Any other failure keeps the round: the open alone is asked again, each distinct error is written and mailed once until a batch opens, and the repository's `batcher` condition carries it until then. The round is cut again only when its members, tips or base change; a refusal that would recur is not cut again until the members, their tips or the base change. Screenshots are best effort. A disabled repository or an open batch being settled leaves only the probe. A failed request or observe is looked at again at the next wake.
