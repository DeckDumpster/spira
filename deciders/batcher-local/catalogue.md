### `batcher.local` (a)

**Trigger:** 30 s; early wake on `lifecycle/`, `planning/`, `batches/` and `gate/#` jobs; `work.submitted` from `sift`; `queue.step.cut_wanted`; `unit.ran` of its legs

**Reads:** Declared store reads the scheduler makes under the task's name: the SUBMITTED and CERTIFIED rows (handed to the observe), the rounds the store holds (a `unit.ran`'s round is judged from them) and the effects asked for and not answered. The observe request reads the rest per `queue.local` repository: open rounds, the pause state, leg units, git, files

**Writes or publishes:** Fetch and assemble of the round tree, the round record, the test-selection corpus leg, staging, certify and image-build legs as units, per-bead certify events, the landing, ejects of red members, withdraw of members that conflict two cuts running (`Returned(batch-conflict)`, with a `send-back` fact and a note naming git's conflicting files, the base, the members ahead and the round), rebase of stale branches, promote or abandon of a round, re-drive of an orphan, incident filings, close of superseded red beads, pause with its ask and alarm; emits `queue.step.publish_wanted` after a landing

**Library:** `deciders::batcher_local` (the decision); `batcher-cut`, `batcher`, `queue`, `round-vm` (the reads and writes it asks for); every write and leg start runs in the `worker-git` program

**On failure:** Single-flight per repository. Each write refuses on a state mismatch (a member not in the round, a bead no longer certified). A leg lost with its unit is re-driven once per orphan, then filed. A failed pause alarm, pause clear or landed-registry clear is tried again at the next wake. A failed close of superseded reds never blocks the landing.
