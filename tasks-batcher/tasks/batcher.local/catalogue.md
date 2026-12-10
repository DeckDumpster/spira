### `batcher.local` (a)

**Trigger:** 30 s; early wake on `lifecycle/`, `planning/`, `batches/` and `gate/#` jobs; `work.submitted` from `sift`; `queue.step.cut_wanted`; `unit.ran` of its legs

**Reads:** Per `queue.local` repository: the certified pool, open rounds, the pause state, leg units

**Writes or publishes:** Fetch and assemble of the round tree, the round record, the test-selection corpus leg, staging, certify and image-build legs as units, per-bead certify events, the landing, ejects of red members, withdraw of members that conflict two cuts running (`Returned(batch-conflict)`, with a `send-back` fact and a note naming git's conflicting files, the base, the members ahead and the round), rebase of stale branches, promote or abandon of a round, re-drive of an orphan, incident filings, close of superseded red beads, pause with its ask and alarm; emits `queue.step.publish_wanted` after a landing

**Library:** `batcher-cut`, `batcher`, `queue`, `round-vm`; every write and leg start runs in the `worker-git` program

**On failure:** Single-flight per repository. Each write refuses on a state mismatch (a member not in the round, a bead no longer certified). A leg lost with its unit is re-driven once per orphan, then filed. A failed pause alarm, pause clear or landed-registry clear is tried again on the next tick. A failed close of superseded reds never blocks the landing.
